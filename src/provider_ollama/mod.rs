// SPDX-License-Identifier: GPL-2.0-or-later

//! Native Ollama ACP v1 provider (`devacp-provider-ollama`).
//!
//! Communicates with `devacp` over ACP JSON-RPC 2.0 on stdio, calls repository
//! tools strictly over the attached HTTP MCP server, and drives Ollama's native
//! `/api/tags`, `/api/show`, and streaming `/api/chat` endpoints.

// Module-private: the parent `provider_ollama` module is private to the
// binary crate; `pub` items here were unreachable-public.
mod acp_server;
mod agent_loop;
mod cli;
mod mcp_client;
mod ollama;
mod schema;

use anyhow::Result;
use clap::Parser;
use cli::ProviderCli;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

pub(crate) async fn run_main() -> Result<()> {
    let args = ProviderCli::parse();
    let cfg = args.into_config()?;

    let filter = match cfg.log_level.as_deref() {
        Some(lvl) => EnvFilter::try_new(lvl).unwrap_or_else(|_| EnvFilter::new("warn")),
        None => EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
    };
    // stdout belongs exclusively to ACP JSON-RPC 2.0 frames.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let ollama_client = Arc::new(ollama::OllamaClient::new(
        cfg.url.clone(),
        cfg.bearer_token.clone(),
    )?);

    let defaults = acp_server::ProviderDefaults {
        model: cfg.model,
        num_ctx: cfg.num_ctx,
        thinking: cfg.thinking,
        keep_alive: cfg.keep_alive,
        temperature: cfg.temperature,
        max_steps: cfg.max_steps,
    };

    acp_server::run_stdio_server(ollama_client, defaults).await
}
