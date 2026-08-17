use serde_json::{json, Value};
use std::time::Duration;

const RPC_USER: &str = "rpcuser";
const RPC_PASS: &str = "rpcpass";

pub struct BitcoindClient {
    rpc_url: String,
    client: reqwest::Client,
}

impl BitcoindClient {
    pub fn new(host: &str, port: u16) -> Self {
        let rpc_url = format!("http://{host}:{port}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("Failed to build HTTP client");
        Self { rpc_url, client }
    }

    pub async fn wait_ready(&self) {
        for i in 0..120u32 {
            if self.rpc_call("getblockchaininfo", json!([])).await.is_ok() {
                tracing::info!("bitcoind ready after {i} polls");
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("bitcoind did not become ready in 60s");
    }

    pub async fn create_wallet(&self, name: &str) {
        let _ = self
            .rpc_call("createwallet", json!([name]))
            .await
            .expect("createwallet failed");
    }

    pub async fn get_new_address(&self) -> String {
        self.rpc_call("getnewaddress", json!([]))
            .await
            .expect("getnewaddress failed")
            .as_str()
            .expect("getnewaddress should return string")
            .to_string()
    }

    pub async fn mine_blocks(&self, count: u64, address: &str) {
        let _ = self
            .rpc_call("generatetoaddress", json!([count, address]))
            .await
            .expect("generatetoaddress failed");
    }

    pub async fn send_to_address(&self, address: &str, amount_btc: f64) -> String {
        self.rpc_call("sendtoaddress", json!([address, amount_btc]))
            .await
            .expect("sendtoaddress failed")
            .as_str()
            .expect("sendtoaddress should return txid")
            .to_string()
    }

    async fn rpc_call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "1.0",
            "id": "e2e",
            "method": method,
            "params": params,
        });

        let response = self
            .client
            .post(&self.rpc_url)
            .basic_auth(RPC_USER, Some(RPC_PASS))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("RPC request failed for {method}: {e}"))?;

        let status = response.status();
        let json: Value = response
            .json()
            .await
            .map_err(|e| format!("RPC JSON decode failed for {method}: {e}"))?;

        if !status.is_success() {
            return Err(format!("RPC HTTP error for {method}: {status}, body: {json}"));
        }

        if !json["error"].is_null() {
            return Err(format!("RPC error for {method}: {}", json["error"]));
        }

        Ok(json["result"].clone())
    }
}
