// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::agents::recipes::AgentRecipe;

#[test]
fn renders_scr_npm_and_pip_containerfiles_with_deduped_packages() {
    let cfg = AgentBuildConfig {
        extra_packages: "curl jq".to_string(),
        ..Default::default()
    };

    let opencode = AgentRecipe::find("opencode").unwrap();
    let r_scr = resolve_containerfile(opencode, &cfg, None).unwrap();
    assert_eq!(r_scr.source, ContainerfileSource::Generated);
    assert!(
        r_scr
            .content
            .contains("FROM docker.io/library/ubuntu:latest")
    );
    assert!(
        r_scr
            .content
            .contains("curl -fsSL 'https://opencode.ai/install' | bash")
    );
    assert!(!r_scr.content.contains("|  bash"));
    assert!(
        r_scr
            .content
            .contains("SHELL [\"/bin/bash\", \"-eio\", \"pipefail\", \"-c\"]")
    );
    assert!(r_scr.content.contains(
        "[ -e '/usr/local/bin/opencode' ] || ln -vs -- \"$bin\" '/usr/local/bin/opencode'"
    ));
    assert!(r_scr.content.contains(
        "[ -e \"/usr/local/bin/agent\" ] || ln -vs -- \"$bin\" \"/usr/local/bin/agent\""
    ));
    assert!(
        r_scr
            .content
            .ends_with("SHELL [\"/bin/bash\", \"-eo\", \"pipefail\", \"-c\"]\n\nENTRYPOINT [\"/usr/local/bin/agent\"]\n")
    );
    assert!(r_scr.content.contains("tar"));
    // Core packages stay separated from agent packages; `curl` is not duplicated in layer 2.
    let run_lines: Vec<&str> = r_scr
        .content
        .lines()
        .filter(|l| l.starts_with("RUN apt-get"))
        .collect();
    assert_eq!(run_lines.len(), 2);
    assert!(run_lines[0].contains("curl"));
    assert!(run_lines[1].contains("jq"));
    assert!(!run_lines[1].contains("curl"));

    let claude = AgentRecipe::find("claude").unwrap();
    let r_npm = resolve_containerfile(claude, &cfg, None).unwrap();
    assert!(r_npm.content.contains("nodejs npm"));
    assert!(
        r_npm
            .content
            .contains("npm install -g '@agentclientprotocol/claude-agent-acp' --omit=dev")
    );
    assert!(r_npm.content.contains("/usr/local/bin/claude-agent-acp"));

    let vibe = AgentRecipe::find("vibe").unwrap();
    let r_pip = resolve_containerfile(vibe, &cfg, None).unwrap();
    assert!(r_pip.content.contains("python3 python3-venv"));
    assert!(
        r_pip
            .content
            .contains("python3 -m venv '/opt/devacp/agent'")
    );
    assert!(r_pip.content.contains("'mistral-vibe'"));
    assert!(r_pip.content.contains("/usr/local/bin/vibe-acp"));

    let goose = AgentRecipe::find("goose").unwrap();
    let r_goose = resolve_containerfile(goose, &cfg, None).unwrap();
    assert!(r_goose.content.contains("bzip2"));
    assert!(r_goose.content.contains("CONFIGURE='false' bash"));

    // Hash is deterministic.
    let r_scr2 = resolve_containerfile(opencode, &cfg, None).unwrap();
    assert_eq!(r_scr.hash, r_scr2.hash);
}

#[test]
fn prefers_custom_containerfile_override_when_present() {
    let tmp = tempfile::tempdir().unwrap();
    let custom_dir = tmp.path().join("containers");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let custom_file = custom_dir.join("Containerfile.opencode");
    std::fs::write(&custom_file, "FROM alpine:latest\nRUN echo custom\n").unwrap();

    let opencode = AgentRecipe::find("opencode").unwrap();
    let cfg = AgentBuildConfig::default();
    let rendered = resolve_containerfile(opencode, &cfg, Some(tmp.path())).unwrap();
    assert_eq!(rendered.source, ContainerfileSource::Custom(custom_file));
    assert!(rendered.content.contains("echo custom"));
}

#[tokio::test]
async fn containerfile_source_label_temp_dir_log_and_validation() {
    assert_eq!(
        ContainerfileSource::Generated.display_label(),
        "generated from recipe"
    );
    assert_eq!(
        ContainerfileSource::Custom(PathBuf::from("/tmp/Containerfile")).display_label(),
        "custom (/tmp/Containerfile)"
    );
    assert!(build_log_path("opencode").ends_with("opencode.log"));

    let opencode = AgentRecipe::find("opencode").unwrap();
    let bad_cfg = AgentBuildConfig {
        install_cmd: "   ".to_string(),
        ..Default::default()
    };
    assert!(resolve_containerfile(opencode, &bad_cfg, None).is_err());

    let bad_pkg_cfg = AgentBuildConfig {
        extra_packages: "curl\nbad".to_string(),
        ..Default::default()
    };
    assert!(resolve_containerfile(opencode, &bad_pkg_cfg, None).is_err());

    let dir = TempBuildDir::create("unit").unwrap();
    let p = dir.path().to_path_buf();
    assert!(p.exists());
    drop(dir);
    assert!(!p.exists());

    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("nested/build.log");
    let log_file = open_build_log(&log_path).await;
    assert!(log_file.is_some());
    assert!(log_path.exists());
}

#[tokio::test]
async fn pump_build_stream_sanitizes_and_writes_raw_log() {
    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("stream.log");
    let log = open_build_log(&log_path).await;
    let (tx, mut rx) = mpsc::channel(256);

    let input = b"\x1b[32mStep 1\x1b[0m\n   \nStep 2\n";
    pump_build_stream(&input[..], log, tx).await;

    let mut got = Vec::new();
    while let Ok(line) = rx.try_recv() {
        got.push(line);
    }
    assert_eq!(
        got.iter().map(|s| s.trim()).collect::<Vec<_>>(),
        vec!["Step 1", "", "Step 2"]
    );
    let raw = std::fs::read_to_string(&log_path).unwrap();
    assert!(raw.contains("\x1b[32mStep 1"));
}

#[tokio::test]
async fn pump_build_stream_continues_after_overlong_line() {
    let (tx, mut rx) = mpsc::channel(256);
    let mut input = vec![b'a'; MAX_BUILD_LOG_LINE_BYTES + 128];
    input.push(b'\n');
    input.extend_from_slice(b"after-long\n");

    pump_build_stream(&input[..], None, tx).await;

    let mut got = Vec::new();
    while let Ok(line) = rx.try_recv() {
        got.push(line);
    }
    assert!(
        got.iter().any(|l| l.contains("truncated")),
        "expected truncation notice, got: {got:?}"
    );
    assert!(
        got.iter().any(|l| l.trim() == "after-long"),
        "expected trailing line after overlong line, got: {got:?}"
    );
}
