//! List the buckets of the account.
//!
//! Bucket management needs the account API key pair (not a bucket token).
//! Required environment variables: `UFILE_PUBLIC_KEY`, `UFILE_PRIVATE_KEY`.

use std::env;

use ufile::{Config, UfileClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = UfileClient::new(Config::new(
        env_var("UFILE_PUBLIC_KEY"),
        env_var("UFILE_PRIVATE_KEY"),
        env::var("UFILE_REGION").unwrap_or_else(|_| "cn-bj".to_string()),
    ))?;

    let buckets = client.describe_bucket(None, 0, 100, None).await?;
    for bucket in &buckets.data_set {
        println!(
            "{:<40} region={:<8} type={:<8} id={}",
            bucket.bucket_name, bucket.region, bucket.bucket_type, bucket.bucket_id
        );
    }
    println!("total: {}", buckets.data_set.len());
    Ok(())
}

fn env_var(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("environment variable {name} is required"))
}
