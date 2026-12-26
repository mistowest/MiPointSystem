use std::{env, net::IpAddr, str::FromStr};

#[derive(Clone, Debug)]
pub struct Settings {
    pub app_name: String,
    pub host: IpAddr,
    pub port: u16,
    pub database_url: String,
}

impl Settings {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let host = env::var("APP_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
        let port = env::var("APP_PORT").unwrap_or_else(|_| "3000".to_owned());
        let database_url = env::var("DATABASE_URL")?;

        Ok(Self {
            app_name: env::var("APP_NAME").unwrap_or_else(|_| "MiPointSystem".to_owned()),
            host: IpAddr::from_str(&host)?,
            port: port.parse()?,
            database_url,
        })
    }
}
