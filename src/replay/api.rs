use std::sync::atomic::{AtomicBool, Ordering};
use reqwest::Client;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReplayPlaybackState {
    #[serde(default)]
    pub time: f64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default)]
    pub length: Option<f64>,
}

fn default_speed() -> f64 {
    1.0
}

pub struct ReplayApiClient {
    client: Client,
    endpoint: String,
    prefer_http: AtomicBool,
}

impl Default for ReplayApiClient {
    fn default() -> Self {
        let client = crate::lcu::create_riot_client_builder()
            .timeout(std::time::Duration::from_millis(800))
            .build()
            .unwrap_or_default();

        Self {
            client,
            endpoint: "https://127.0.0.1:2999/replay/playback".to_string(),
            prefer_http: AtomicBool::new(false),
        }
    }
}

impl ReplayApiClient {
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub async fn get_playback_state(&self) -> Result<Option<ReplayPlaybackState>, reqwest::Error> {
        let http_url = "http://127.0.0.1:2999/replay/playback";
        let resp_opt = if self.prefer_http.load(Ordering::Relaxed) {
            if let Ok(r) = self.client.get(http_url).send().await {
                Some(r)
            } else if let Ok(r) = self.client.get(&self.endpoint).send().await {
                self.prefer_http.store(false, Ordering::Relaxed);
                Some(r)
            } else {
                None
            }
        } else if let Ok(r) = self.client.get(&self.endpoint).send().await {
            Some(r)
        } else if let Ok(r) = self.client.get(http_url).send().await {
            self.prefer_http.store(true, Ordering::Relaxed);
            Some(r)
        } else {
            None
        };

        if let Some(resp) = resp_opt {
            if resp.status().is_success() {
                if let Ok(state) = resp.json::<ReplayPlaybackState>().await {
                    return Ok(Some(state));
                }
            }
        }
        Ok(None)
    }
}
