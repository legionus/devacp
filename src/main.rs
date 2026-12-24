// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    devacp::run().await
}
