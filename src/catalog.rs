use serde::Serialize;
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CatalogOffer {
    pub version: i32,
    pub currency: String,
    pub amount: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CatalogProduct {
    pub sku: String,
    pub name: String,
    pub description: String,
    pub product_kind: String,
    pub offers: Vec<CatalogOffer>,
}

#[derive(Debug, Error)]
pub enum CatalogError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(FromRow)]
struct PublishedCatalogRow {
    product_id: Uuid,
    sku: String,
    name: String,
    description: String,
    product_kind: String,
    version: i32,
    currency: String,
    amount: i64,
}

/// Returns only active products with currently published offers.
/// Internal product and offer UUIDs are deliberately not exposed to clients.
pub async fn list_published_catalog(pool: &PgPool) -> Result<Vec<CatalogProduct>, CatalogError> {
    let rows = sqlx::query_as::<_, PublishedCatalogRow>(
        "SELECT product.id AS product_id,
                product.sku,
                product.name,
                product.description,
                product.product_kind,
                offer.version,
                offer.currency,
                offer.amount
           FROM catalog_products AS product
           JOIN catalog_offers AS offer ON offer.product_id = product.id
          WHERE product.status = 'active'
            AND offer.status = 'published'
          ORDER BY product.sku, offer.currency",
    )
    .fetch_all(pool)
    .await?;

    let mut products: Vec<CatalogProduct> = Vec::new();
    let mut current_product_id: Option<Uuid> = None;

    for row in rows {
        if current_product_id != Some(row.product_id) {
            current_product_id = Some(row.product_id);
            products.push(CatalogProduct {
                sku: row.sku,
                name: row.name,
                description: row.description,
                product_kind: row.product_kind,
                offers: Vec::new(),
            });
        }

        if let Some(product) = products.last_mut() {
            product.offers.push(CatalogOffer {
                version: row.version,
                currency: row.currency,
                amount: row.amount.to_string(),
            });
        }
    }

    Ok(products)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_lists_only_active_products_and_published_offers() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let sku = format!("TEST-{}", &suffix[..12].to_ascii_uppercase());

        let product_id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalog_products (sku, name, description, product_kind, status)
             VALUES ($1, 'Catalog test item', 'Published fixture', 'digital', 'active')
             RETURNING id",
        )
        .bind(&sku)
        .fetch_one(&pool)
        .await
        .expect("create active catalog product");

        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             VALUES ($1, 1, 'BRL', 2590, 'published'),
                    ($1, 2, 'MPT', 100, 'draft')",
        )
        .bind(product_id)
        .execute(&pool)
        .await
        .expect("create catalog offers");

        let archived_sku = format!("ARCH-{}", &suffix[..12].to_ascii_uppercase());
        let archived_id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'Archived item', 'service', 'archived')
             RETURNING id",
        )
        .bind(&archived_sku)
        .fetch_one(&pool)
        .await
        .expect("create archived product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             VALUES ($1, 1, 'BRL', 500, 'published')",
        )
        .bind(archived_id)
        .execute(&pool)
        .await
        .expect("create archived product offer");

        let catalog = list_published_catalog(&pool)
            .await
            .expect("list published catalog");
        let item = catalog
            .iter()
            .find(|product| product.sku == sku)
            .expect("active product appears");
        assert_eq!(item.offers.len(), 1);
        assert_eq!(item.offers[0].currency, "BRL");
        assert_eq!(item.offers[0].amount, "2590");
        assert!(!catalog.iter().any(|product| product.sku == archived_sku));

        pool.close().await;
    }
}
