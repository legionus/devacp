// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

#[path = "../provider_ollama/mod.rs"]
mod provider_ollama;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    provider_ollama::run_main().await
}
