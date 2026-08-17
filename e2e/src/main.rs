mod albyhub;
mod bitcoind;
mod bridge;
mod docker;

use std::path::PathBuf;
use std::time::Duration;

const PASSWORD: &str = "test123";
const BITCOIND_RPC_PORT: u16 = 18544;
const ALICE_ALBYHUB_PORT: u16 = 18181;
const BOB_ALBYHUB_PORT: u16 = 18182;
const ALICE_BRIDGE_PORT: u16 = 9081;
const BOB_BRIDGE_PORT: u16 = 9082;
const RELAY_HOST_PORT: u16 = 7778;
const CHANNEL_AMOUNT_SATS: i64 = 2_000_000;
const INVOICE_AMOUNT_SATS: u64 = 10_000;

const NWC_SCOPES: &[&str] = &[
    "get_info",
    "get_balance",
    "pay_invoice",
    "make_invoice",
    "lookup_invoice",
    "list_transactions",
    "notifications",
];

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    match run_scenario().await {
        Ok(()) => {
            tracing::info!("=== PASS ===");
        }
        Err(e) => {
            tracing::error!("=== FAIL === {e:#}");
            std::process::exit(1);
        }
    }
}

async fn run_scenario() -> anyhow::Result<()> {
    // Determine paths
    let e2e_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let compose_file = e2e_dir.join("docker-compose.yml");
    let output_dir = std::env::var("OUTPUT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            std::env::temp_dir().join(format!("rest-nwc-bridge-e2e-{ts}"))
        });
    std::fs::create_dir_all(&output_dir)?;
    tracing::info!("Output directory: {}", output_dir.display());

    // Find rest-nwc-bridge binary
    let bridge_binary = find_bridge_binary(&e2e_dir)?;
    tracing::info!("Bridge binary: {}", bridge_binary);

    // ── Phase 1: Infrastructure ──────────────────────────────────
    tracing::info!("Phase 1: Starting infrastructure");
    let mut compose = docker::ComposeHandle::up(compose_file).await?;

    let btc = bitcoind::BitcoindClient::new("127.0.0.1", BITCOIND_RPC_PORT);
    btc.wait_ready().await;
    btc.create_wallet("testwallet").await;

    // Mine 110 blocks for coinbase maturity
    let miner_addr = btc.get_new_address().await;
    btc.mine_blocks(110, &miner_addr).await;
    tracing::info!("Mined 110 blocks");

    // ── Phase 2: Wallet setup ────────────────────────────────────
    tracing::info!("Phase 2: Setting up wallets");

    let mut alice_hub = albyhub::AlbyHubClient::new(&format!(
        "http://127.0.0.1:{ALICE_ALBYHUB_PORT}"
    ));
    let mut bob_hub = albyhub::AlbyHubClient::new(&format!(
        "http://127.0.0.1:{BOB_ALBYHUB_PORT}"
    ));

    alice_hub.wait_ready().await;
    bob_hub.wait_ready().await;

    // Setup and start Alice
    alice_hub.setup(PASSWORD).await?;
    alice_hub.start(PASSWORD).await?;
    alice_hub.wait_node_ready().await?;

    // Setup and start Bob
    bob_hub.setup(PASSWORD).await?;
    bob_hub.start(PASSWORD).await?;
    bob_hub.wait_node_ready().await?;

    // Create NWC apps
    let scopes: Vec<String> = NWC_SCOPES.iter().map(|s| s.to_string()).collect();
    let alice_app = alice_hub
        .create_app("alice-e2e", scopes.clone())
        .await?;
    let bob_app = bob_hub.create_app("bob-e2e", scopes).await?;
    tracing::info!("Alice NWC URI: {}", &alice_app.pairing_uri[..60]);
    tracing::info!("Bob NWC URI: {}", &bob_app.pairing_uri[..60]);

    // Get node connection info
    let alice_info = alice_hub.get_connection_info().await?;
    let bob_info = bob_hub.get_connection_info().await?;
    tracing::info!("Alice pubkey: {} addr: {}:{}", alice_info.pubkey, alice_info.address, alice_info.port);
    tracing::info!("Bob pubkey: {} addr: {}:{}", bob_info.pubkey, bob_info.address, bob_info.port);

    // ── Phase 3: Fund and connect ────────────────────────────────
    tracing::info!("Phase 3: Funding wallets and opening channel");

    // Get on-chain addresses
    let alice_addr = alice_hub.get_address().await?;
    let bob_addr = bob_hub.get_address().await?;
    tracing::info!("Alice address: {alice_addr}");
    tracing::info!("Bob address: {bob_addr}");

    // Fund both wallets
    btc.send_to_address(&alice_addr, 0.1).await;
    btc.send_to_address(&bob_addr, 0.1).await;
    btc.mine_blocks(6, &miner_addr).await;
    tracing::info!("Funded both wallets, mined 6 blocks");

    // Poll until on-chain balance confirmed — mine additional blocks
    // to help LDK sync
    let btc_ref = &btc;
    let miner_ref = &miner_addr;
    poll_until(
        "Alice on-chain balance",
        Duration::from_secs(120),
        Duration::from_secs(3),
        || async {
            // Mine a block each poll to trigger LDK chain sync
            btc_ref.mine_blocks(1, miner_ref).await;
            let b = alice_hub.get_balances().await?;
            tracing::debug!("Alice balances: onchain.spendable={}", b.onchain.spendable);
            Ok(b.onchain.spendable > 0)
        },
    )
    .await?;
    poll_until(
        "Bob on-chain balance",
        Duration::from_secs(120),
        Duration::from_secs(3),
        || async {
            btc_ref.mine_blocks(1, miner_ref).await;
            let b = bob_hub.get_balances().await?;
            tracing::debug!("Bob balances: onchain.spendable={}", b.onchain.spendable);
            Ok(b.onchain.spendable > 0)
        },
    )
    .await?;

    // Connect Alice to Bob as peer
    alice_hub
        .connect_peer(&bob_info.pubkey, &bob_info.address, bob_info.port)
        .await?;
    tracing::info!("Alice connected to Bob");

    // Open channel Alice → Bob
    let ch = alice_hub
        .open_channel(&bob_info.pubkey, CHANNEL_AMOUNT_SATS)
        .await?;
    tracing::info!("Channel opened, funding tx: {:?}", ch.funding_tx_id);

    // Mine blocks for channel confirmation
    btc.mine_blocks(6, &miner_addr).await;

    // Poll until channel active on both sides
    poll_until(
        "Alice channel active",
        Duration::from_secs(120),
        Duration::from_millis(1000),
        || async {
            let channels = alice_hub.list_channels().await?;
            Ok(channels.iter().any(|c| c.active))
        },
    )
    .await?;
    poll_until(
        "Bob channel active",
        Duration::from_secs(120),
        Duration::from_millis(1000),
        || async {
            let channels = bob_hub.list_channels().await?;
            Ok(channels.iter().any(|c| c.active))
        },
    )
    .await?;

    // Gossip propagation
    btc.mine_blocks(6, &miner_addr).await;
    tracing::info!("Waiting 5s for gossip propagation");
    tokio::time::sleep(Duration::from_secs(5)).await;

    // ── Phase 4: Start bridges ───────────────────────────────────
    tracing::info!("Phase 4: Starting rest-nwc-bridge instances");

    // Rewrite relay URL in NWC URIs: Docker-internal ws://relay:7777
    // is not reachable from host, replace with ws://127.0.0.1:{RELAY_HOST_PORT}
    let host_relay = format!("ws%3A%2F%2F127.0.0.1%3A{RELAY_HOST_PORT}");
    let alice_nwc = alice_app
        .pairing_uri
        .replace("ws%3A%2F%2Frelay%3A7777", &host_relay)
        .replace("ws://relay:7777", &format!("ws://127.0.0.1:{RELAY_HOST_PORT}"));
    let bob_nwc = bob_app
        .pairing_uri
        .replace("ws%3A%2F%2Frelay%3A7777", &host_relay)
        .replace("ws://relay:7777", &format!("ws://127.0.0.1:{RELAY_HOST_PORT}"));
    tracing::info!("Alice NWC (rewritten): {}...", &alice_nwc[..60]);
    tracing::info!("Bob NWC (rewritten): {}...", &bob_nwc[..60]);

    let mut alice_bridge_proc = bridge::BridgeProcess::spawn(
        "alice-bridge",
        &bridge_binary,
        &alice_nwc,
        ALICE_BRIDGE_PORT,
        &output_dir,
    )?;

    let mut bob_bridge_proc = bridge::BridgeProcess::spawn(
        "bob-bridge",
        &bridge_binary,
        &bob_nwc,
        BOB_BRIDGE_PORT,
        &output_dir,
    )?;

    let alice = bridge::BridgeClient::new(&format!(
        "http://127.0.0.1:{ALICE_BRIDGE_PORT}"
    ));
    let bob = bridge::BridgeClient::new(&format!(
        "http://127.0.0.1:{BOB_BRIDGE_PORT}"
    ));

    alice.wait_ready().await;
    bob.wait_ready().await;

    // ── Phase 5: Test scenario ───────────────────────────────────
    tracing::info!("Phase 5: Running test scenario — Alice pays Bob");

    // Step 1: GET /info
    tracing::info!("Step 1: GET /info on both bridges");
    let alice_info_resp = alice.get_info().await?;
    let bob_info_resp = bob.get_info().await?;
    assert!(
        alice_info_resp.methods.len() > 0,
        "Alice /info should have methods"
    );
    assert!(
        bob_info_resp.methods.len() > 0,
        "Bob /info should have methods"
    );
    tracing::info!("  Alice methods: {:?}", alice_info_resp.methods);
    tracing::info!("  Bob methods: {:?}", bob_info_resp.methods);

    // Step 2: GET /balance
    tracing::info!("Step 2: GET /balance on both bridges");
    let alice_bal_before = alice.get_balance().await?;
    let bob_bal_before = bob.get_balance().await?;
    tracing::info!(
        "  Alice balance: {} msats",
        alice_bal_before.balance_msats
    );
    tracing::info!(
        "  Bob balance: {} msats",
        bob_bal_before.balance_msats
    );

    // Step 3: Bob creates invoice
    tracing::info!("Step 3: Bob creates invoice for {INVOICE_AMOUNT_SATS} sats");
    let invoice_resp = bob
        .create_invoice(INVOICE_AMOUNT_SATS, Some("e2e test payment".to_string()))
        .await?;
    let invoice = &invoice_resp.invoice;
    let payment_hash = invoice_resp
        .payment_hash
        .as_ref()
        .expect("invoice should have payment_hash");
    tracing::info!("  Invoice: {}...", &invoice[..40]);
    tracing::info!("  Payment hash: {payment_hash}");

    // Step 4: Alice pays invoice
    tracing::info!("Step 4: Alice pays Bob's invoice");
    let pay_resp = alice.pay_invoice(invoice, None).await?;
    tracing::info!("  Preimage: {}", pay_resp.preimage);
    assert!(
        !pay_resp.preimage.is_empty(),
        "pay should return preimage"
    );

    // Step 5: Verify balances changed
    tracing::info!("Step 5: Verifying balances changed");
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Check Alice balance via bridge (NWC)
    let alice_bal_after = alice.get_balance().await?;
    tracing::info!(
        "  Alice (NWC): {} → {} msats",
        alice_bal_before.balance_msats,
        alice_bal_after.balance_msats
    );
    assert!(
        alice_bal_after.balance_msats < alice_bal_before.balance_msats,
        "Alice balance should decrease"
    );

    // Check Bob balance via bridge (NWC) — may be 0 due to NWC/LDK reporting
    let bob_bal_after = bob.get_balance().await?;
    tracing::info!(
        "  Bob (NWC): {} → {} msats",
        bob_bal_before.balance_msats,
        bob_bal_after.balance_msats
    );

    // Note: Bob's NWC balance may report 0 because the received amount
    // (10,000 sats) is below the channel reserve (1% of 2M sats = 20,000 sats).
    // We verify the payment via lookup_invoice and list_transactions instead.

    // Step 6: Lookup invoice
    tracing::info!("Step 6: Bob looks up invoice by payment hash");
    let lookup = bob.lookup_invoice(payment_hash).await?;
    tracing::info!("  State: {:?}", lookup.state);
    assert_eq!(
        lookup.state.as_deref(),
        Some("settled"),
        "invoice should be settled"
    );

    // Step 7: List transactions
    tracing::info!("Step 7: Checking transactions on both bridges");
    let alice_txs = alice.list_transactions().await?;
    let bob_txs = bob.list_transactions().await?;
    tracing::info!(
        "  Alice transactions: {}",
        alice_txs.transactions.len()
    );
    tracing::info!("  Bob transactions: {}", bob_txs.transactions.len());
    assert!(
        alice_txs
            .transactions
            .iter()
            .any(|t| t.payment_hash == *payment_hash),
        "Alice should have the payment in transactions"
    );
    assert!(
        bob_txs
            .transactions
            .iter()
            .any(|t| t.payment_hash == *payment_hash),
        "Bob should have the payment in transactions"
    );

    // Step 8: Verify processes alive
    tracing::info!("Step 8: Verifying bridge processes alive");
    alice_bridge_proc.check_alive()?;
    bob_bridge_proc.check_alive()?;

    // ── Phase 6: Cleanup ─────────────────────────────────────────
    tracing::info!("Phase 6: Cleanup");
    alice_bridge_proc.kill().await;
    bob_bridge_proc.kill().await;
    compose.down().await?;

    let keep = std::env::var("KEEP_OUTPUT").is_ok();
    if !keep {
        let _ = std::fs::remove_dir_all(&output_dir);
    } else {
        tracing::info!("Output kept at {}", output_dir.display());
    }

    Ok(())
}

/// Find the rest-nwc-bridge binary. Check REST_NWC_BRIDGE_BINARY env,
/// then look for it in the parent project's target/release and target/debug.
fn find_bridge_binary(e2e_dir: &std::path::Path) -> anyhow::Result<String> {
    if let Ok(bin) = std::env::var("REST_NWC_BRIDGE_BINARY") {
        return Ok(bin);
    }
    let project_root = e2e_dir.parent().unwrap();
    for profile in &["release", "debug"] {
        let path = project_root
            .join("target")
            .join(profile)
            .join("rest-nwc-bridge");
        if path.exists() {
            return Ok(path.to_string_lossy().to_string());
        }
    }
    anyhow::bail!(
        "rest-nwc-bridge binary not found. Build with `cargo build --release` \
         or set REST_NWC_BRIDGE_BINARY"
    );
}

/// Poll a condition until it returns true, or bail after timeout.
async fn poll_until<F, Fut>(
    label: &str,
    timeout: Duration,
    interval: Duration,
    f: F,
) -> anyhow::Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match f().await {
            Ok(true) => {
                tracing::info!("{label}: ready");
                return Ok(());
            }
            Ok(false) => {}
            Err(e) => {
                tracing::debug!("{label}: poll error: {e:#}");
            }
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("{label}: timed out after {timeout:?}");
        }
        tokio::time::sleep(interval).await;
    }
}
