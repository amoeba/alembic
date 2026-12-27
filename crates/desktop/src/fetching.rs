use std::{error::Error, io::Read};

use libalembic::community::{self, CommunityServer};
use serde::Deserialize;

use crate::backend::{News, NewsEntry};

// URLs
pub const NEWS_URL: &str = "https://gist.githubusercontent.com/amoeba/cb65198f3c1c59ba945daea6f5484161/raw/ed4cd3733bbc3ec92164162fbe247ebb190fc377/news.json";

// Wrapper around fetch requests
pub enum FetchWrapper<T> {
    NotStarted,
    Started,
    #[allow(dead_code)]
    Retrying(u32),
    Success(T),
    Failed(Box<dyn Error + Send + Sync>),
}

// Message types for every background fetch we do
pub enum BackgroundFetchRequest {
    FetchNews,
    FetchCommunityServers,
}

pub enum BackgroundFetchUpdateMessage {
    NewsUpdate(FetchWrapper<News>),
    CommunityServersUpdate(FetchWrapper<Vec<CommunityServer>>),
}

// Structs for resources we fetch
#[derive(Deserialize, Debug)]
pub struct NewsResponseInner {
    pub records: Vec<NewsEntry>,
}

#[derive(Deserialize, Debug)]
pub struct NewsResponse {
    pub news: NewsResponseInner,
}

// Actual fetching implementations go here
pub fn fetch_news() -> Result<NewsResponse, Box<dyn Error>> {
    let mut r = reqwest::blocking::get(NEWS_URL)?;

    let mut buf: String = String::new();
    r.read_to_string(&mut buf)?;

    Ok(serde_json::from_str::<NewsResponse>(&buf)?)
}

pub fn fetch_community_servers_list() -> anyhow::Result<Vec<CommunityServer>> {
    let response = reqwest::blocking::get(community::URL)?.error_for_status()?;
    community::parse(&response.text()?)
}
