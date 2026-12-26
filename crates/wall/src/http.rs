use std::time::Duration;

use anyhow::{Context as _, Result};

/// Download some text. Blocks, for up to 15 seconds.
pub fn get(url: &str) -> Result<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    agent
        .get(url)
        .call()
        .and_then(|mut response| response.body_mut().read_to_string())
        .context("Couldn't reach GitHub")
}
