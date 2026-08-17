use serde::{Deserialize, Serialize};
use std::time::Duration;

pub struct AlbyHubClient {
    base_url: String,
    client: reqwest::Client,
    jwt: Option<String>,
}

// -- Request/Response types --

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupRequest {
    #[serde(rename = "backendType")]
    backend_type: String,
    unlock_password: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    unlock_password: String,
}

#[derive(Deserialize)]
struct StartResponse {
    token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateAppRequest {
    name: String,
    scopes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAppResponse {
    pub pairing_uri: String,
    #[serde(rename = "pairingPublicKey")]
    pub pubkey: String,
    pub wallet_pubkey: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub setup_completed: bool,
    pub running: bool,
    pub network: Option<String>,
    pub startup_state: Option<String>,
    pub startup_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeConnectionInfo {
    pub pubkey: String,
    pub address: String,
    pub port: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectPeerRequest {
    pubkey: String,
    address: String,
    port: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenChannelRequest {
    pubkey: String,
    amount_sats: i64,
    public: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenChannelResponse {
    pub funding_tx_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: Option<String>,
    pub remote_pubkey: String,
    pub active: bool,
    pub status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalancesResponse {
    pub onchain: OnchainBalance,
    pub lightning: LightningBalance,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnchainBalance {
    pub spendable: i64,
    pub total: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LightningBalance {
    pub total_spendable: i64,
    pub total_receivable: i64,
}

// -- Implementation --

impl AlbyHubClient {
    pub fn new(base_url: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("Failed to build HTTP client");
        Self {
            base_url: base_url.to_string(),
            client,
            jwt: None,
        }
    }

    fn auth_header(&self) -> Option<String> {
        self.jwt.as_ref().map(|t| format!("Bearer {t}"))
    }

    pub async fn wait_ready(&self) {
        for i in 0..120u32 {
            let ok = self
                .client
                .get(format!("{}/api/info", self.base_url))
                .send()
                .await
                .is_ok();
            if ok {
                tracing::info!("AlbyHub {} ready after {i} polls", self.base_url);
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("AlbyHub {} did not become ready in 60s", self.base_url);
    }

    pub async fn get_info(&self) -> anyhow::Result<InfoResponse> {
        let resp = self
            .client
            .get(format!("{}/api/info", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn setup(&self, password: &str) -> anyhow::Result<()> {
        self.client
            .post(format!("{}/api/setup", self.base_url))
            .json(&SetupRequest {
                backend_type: "LDK".to_string(),
                unlock_password: password.to_string(),
            })
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn start(&mut self, password: &str) -> anyhow::Result<()> {
        let resp: StartResponse = self
            .client
            .post(format!("{}/api/start", self.base_url))
            .json(&StartRequest {
                unlock_password: password.to_string(),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.jwt = Some(resp.token);
        tracing::info!("AlbyHub {} started, JWT acquired", self.base_url);
        Ok(())
    }

    pub async fn wait_node_ready(&self) -> anyhow::Result<()> {
        for i in 0..240u32 {
            let info = self.get_info().await?;
            if info.running {
                tracing::info!(
                    "AlbyHub {} node running after {i} polls",
                    self.base_url
                );
                return Ok(());
            }
            if i % 10 == 0 {
                tracing::info!(
                    "AlbyHub {} waiting for node: running={}, startup_state={:?}, startup_error={:?}",
                    self.base_url,
                    info.running,
                    info.startup_state,
                    info.startup_error,
                );
            }
            if let Some(ref err) = info.startup_error {
                if !err.is_empty() {
                    anyhow::bail!(
                        "AlbyHub {} startup error: {err}",
                        self.base_url,
                    );
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        anyhow::bail!(
            "AlbyHub {} node did not start in 120s",
            self.base_url
        );
    }

    pub async fn create_app(&self, name: &str, scopes: Vec<String>) -> anyhow::Result<CreateAppResponse> {
        let resp = self
            .client
            .post(format!("{}/api/apps", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .json(&CreateAppRequest {
                name: name.to_string(),
                scopes,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn get_address(&self) -> anyhow::Result<String> {
        let resp = self
            .client
            .post(format!("{}/api/wallet/new-address", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn get_connection_info(&self) -> anyhow::Result<NodeConnectionInfo> {
        let resp = self
            .client
            .get(format!("{}/api/node/connection-info", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn get_balances(&self) -> anyhow::Result<BalancesResponse> {
        let resp = self
            .client
            .get(format!("{}/api/balances", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn connect_peer(
        &self,
        pubkey: &str,
        address: &str,
        port: u16,
    ) -> anyhow::Result<()> {
        self.client
            .post(format!("{}/api/peers", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .json(&ConnectPeerRequest {
                pubkey: pubkey.to_string(),
                address: address.to_string(),
                port,
            })
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn open_channel(
        &self,
        pubkey: &str,
        amount_sats: i64,
    ) -> anyhow::Result<OpenChannelResponse> {
        let resp = self
            .client
            .post(format!("{}/api/channels", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .json(&OpenChannelRequest {
                pubkey: pubkey.to_string(),
                amount_sats,
                public: true,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn list_channels(&self) -> anyhow::Result<Vec<Channel>> {
        let resp = self
            .client
            .get(format!("{}/api/channels", self.base_url))
            .header("Authorization", self.auth_header().unwrap())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }
}
