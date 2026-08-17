use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Child;

// -- Response types (matching rest-nwc-bridge models.rs) --

#[derive(Debug, Deserialize)]
pub struct InfoResponse {
    pub alias: Option<String>,
    pub color: Option<String>,
    pub pubkey: Option<String>,
    pub network: Option<String>,
    pub block_height: Option<u32>,
    pub block_hash: Option<String>,
    pub methods: Vec<String>,
    pub notifications: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct BalanceResponse {
    pub balance_msats: u64,
    pub balance_sats: u64,
}

#[derive(Debug, Serialize)]
pub struct PayRequest {
    pub invoice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct PayResponse {
    pub preimage: String,
    pub fees_paid: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CreateInvoiceRequest {
    pub amount_sats: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateInvoiceResponse {
    pub invoice: String,
    pub payment_hash: Option<String>,
    pub expires_at: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct InvoiceResponse {
    #[serde(rename = "type")]
    pub transaction_type: Option<String>,
    pub state: Option<String>,
    pub invoice: Option<String>,
    pub description: Option<String>,
    pub preimage: Option<String>,
    pub payment_hash: String,
    pub amount: u64,
    pub fees_paid: u64,
    pub created_at: Option<u64>,
    pub expires_at: Option<u64>,
    pub settled_at: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct TransactionsResponse {
    pub transactions: Vec<InvoiceResponse>,
}

#[derive(Debug, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}

// -- Bridge process --

pub struct BridgeProcess {
    name: String,
    child: Option<Child>,
    log_path: PathBuf,
}

impl BridgeProcess {
    pub fn spawn(
        name: &str,
        binary: &str,
        nwc_uri: &str,
        port: u16,
        log_dir: &Path,
    ) -> anyhow::Result<Self> {
        let log_path = log_dir.join(format!("{name}.log"));
        let log_file = std::fs::File::create(&log_path)?;
        let stderr_file = log_file.try_clone()?;

        tracing::info!("Spawning {name} on port {port}");
        tracing::info!("  log: {}", log_path.display());

        let child = tokio::process::Command::new(binary)
            .env("NWC_URI", nwc_uri)
            .env("PORT", port.to_string())
            .env("RUST_LOG", "rest_nwc_bridge=info,nwc=info")
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(stderr_file))
            .kill_on_drop(true)
            .spawn()?;

        Ok(Self {
            name: name.to_string(),
            child: Some(child),
            log_path,
        })
    }

    pub fn check_alive(&mut self) -> anyhow::Result<()> {
        if let Some(ref mut child) = self.child {
            match child.try_wait()? {
                Some(status) => {
                    anyhow::bail!(
                        "{} exited with {status}. See log: {}",
                        self.name,
                        self.log_path.display()
                    );
                }
                None => Ok(()),
            }
        } else {
            anyhow::bail!("{} already stopped", self.name);
        }
    }

    pub async fn kill(&mut self) {
        if let Some(ref mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            tracing::info!("{} killed", self.name);
        }
    }
}

impl Drop for BridgeProcess {
    fn drop(&mut self) {
        if let Some(ref mut child) = self.child {
            let _ = child.start_kill();
            tracing::info!("{} killed (drop)", self.name);
        }
    }
}

// -- Bridge HTTP client --

pub struct BridgeClient {
    base_url: String,
    client: reqwest::Client,
}

impl BridgeClient {
    pub fn new(base_url: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .expect("Failed to build HTTP client");
        Self {
            base_url: base_url.to_string(),
            client,
        }
    }

    pub async fn wait_ready(&self) {
        for i in 0..60u32 {
            if self.get_info().await.is_ok() {
                tracing::info!("Bridge {} ready after {i} polls", self.base_url);
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("Bridge {} did not become ready in 30s", self.base_url);
    }

    pub async fn get_info(&self) -> anyhow::Result<InfoResponse> {
        let resp = self
            .client
            .get(format!("{}/info", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn get_balance(&self) -> anyhow::Result<BalanceResponse> {
        let resp = self
            .client
            .get(format!("{}/balance", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn pay_invoice(
        &self,
        invoice: &str,
        amount: Option<u64>,
    ) -> anyhow::Result<PayResponse> {
        let resp = self
            .client
            .post(format!("{}/pay", self.base_url))
            .json(&PayRequest {
                invoice: invoice.to_string(),
                amount,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn create_invoice(
        &self,
        amount_sats: u64,
        description: Option<String>,
    ) -> anyhow::Result<CreateInvoiceResponse> {
        let resp = self
            .client
            .post(format!("{}/invoice", self.base_url))
            .json(&CreateInvoiceRequest {
                amount_sats,
                description,
                description_hash: None,
                expiry: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn lookup_invoice(
        &self,
        payment_hash: &str,
    ) -> anyhow::Result<InvoiceResponse> {
        let resp = self
            .client
            .get(format!("{}/invoice/{}", self.base_url, payment_hash))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    pub async fn list_transactions(&self) -> anyhow::Result<TransactionsResponse> {
        let resp = self
            .client
            .get(format!("{}/transactions", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }
}
