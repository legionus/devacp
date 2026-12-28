// SPDX-License-Identifier: GPL-2.0-or-later

//! Disk usage reporting (`devacp system df`) and safe cleanup (`devacp system prune`).

use crate::agents::probe::find_in_path;
use crate::config::AppConfig;
use crate::sandbox::inspect::{
    SandboxEndpoint, load_live_runtime_info_from_dir, sandboxes_state_root,
};
use crate::sandbox::run_command_bounded;
use crate::sessions::{SessionStore, default_job_outputs_dir, default_sessions_db_path};
use crate::util::xdg_path;
use anyhow::{Context, Result, anyhow};
use clap::ValueEnum;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;

const PODMAN_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const PODMAN_JSON_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Protect recent prepare temp dirs when `--older-than` is not specified.
const RECENT_PREP_GRACE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum)]
pub(crate) enum SystemCategory {
    JobLogs,
    Logs,
    Containers,
    VmRuns,
    SandboxImages,
    AgentImages,
    VmSnapshots,
    VmImages,
}

impl SystemCategory {
    pub(crate) const fn all() -> [Self; 8] {
        [
            Self::JobLogs,
            Self::Logs,
            Self::Containers,
            Self::VmRuns,
            Self::SandboxImages,
            Self::AgentImages,
            Self::VmSnapshots,
            Self::VmImages,
        ]
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::JobLogs => "job-logs",
            Self::Logs => "logs",
            Self::Containers => "containers",
            Self::VmRuns => "vm-runs",
            Self::SandboxImages => "sandbox-images",
            Self::AgentImages => "agent-images",
            Self::VmSnapshots => "vm-snapshots",
            Self::VmImages => "vm-images",
        }
    }

    pub(crate) const fn is_default_prune(self) -> bool {
        matches!(
            self,
            Self::JobLogs | Self::Logs | Self::Containers | Self::VmRuns
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SystemPaths {
    pub job_outputs_dir: PathBuf,
    pub sandboxes_state_dir: PathBuf,
    pub agent_builds_dir: PathBuf,
    pub vm_images_dir: PathBuf,
    pub vm_snapshots_dir: PathBuf,
    pub vm_runs_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub sessions_db_path: PathBuf,
}

impl SystemPaths {
    pub(crate) fn from_config(cfg: &AppConfig) -> Self {
        let agent_builds_dir = xdg_path(
            "XDG_STATE_HOME",
            &[".local", "state"],
            &["devacp", "agent-builds"],
        )
        .unwrap_or_else(|| std::env::temp_dir().join("devacp-agent-builds"));
        let vm_images_dir = xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "images"])
            .unwrap_or_else(|| std::env::temp_dir().join("devacp-images"));
        let vm_snapshots_dir = xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "qemu"])
            .unwrap_or_else(|| std::env::temp_dir().join("devacp-qemu"));
        let vm_runs_dir = xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "qemu", "runs"])
            .unwrap_or_else(|| std::env::temp_dir().join("devacp-qemu-runs"));
        let sessions_db_path = cfg
            .sessions
            .db_path
            .clone()
            .unwrap_or_else(default_sessions_db_path);
        Self {
            job_outputs_dir: default_job_outputs_dir(),
            sandboxes_state_dir: sandboxes_state_root(),
            agent_builds_dir,
            vm_images_dir,
            vm_snapshots_dir,
            vm_runs_dir,
            temp_dir: std::env::temp_dir(),
            sessions_db_path,
        }
    }
}

/// Parse a positive duration specifier (`<N>s`, `<N>m`, `<N>h`, `<N>d`, `<N>w`).
pub(crate) fn parse_duration_spec(raw: &str) -> Result<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Duration cannot be empty"));
    }
    let split = trimmed.find(|c: char| !c.is_ascii_digit()).ok_or_else(|| {
        anyhow!("Invalid duration '{trimmed}': expected suffix s, m, h, d, or w (e.g. 7d)")
    })?;
    let (num_str, unit) = trimmed.split_at(split);
    if num_str.is_empty() {
        return Err(anyhow!("Invalid duration '{trimmed}': missing number"));
    }
    let amount: u64 = num_str
        .parse()
        .map_err(|_| anyhow!("Invalid duration '{trimmed}': number overflow"))?;
    if amount == 0 {
        return Err(anyhow!("Invalid duration '{trimmed}': must be > 0"));
    }
    let factor: u64 = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => {
            return Err(anyhow!(
                "Invalid duration unit '{unit}' in '{trimmed}': expected s, m, h, d, or w"
            ));
        }
    };
    let secs = amount
        .checked_mul(factor)
        .ok_or_else(|| anyhow!("Invalid duration '{trimmed}': duration overflow"))?;
    Ok(Duration::from_secs(secs))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PodmanContainerEntry {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub image_id: String,
    pub size_bytes: u64,
    pub created_ts: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PodmanImageEntry {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub labels: HashMap<String, String>,
    pub size_bytes: u64,
    pub created_ts: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PodmanInventory {
    pub available: bool,
    pub containers: Vec<PodmanContainerEntry>,
    pub images: Vec<PodmanImageEntry>,
}

fn json_u64(val: Option<&Value>) -> u64 {
    match val {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn json_string_vec(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn parse_container_size(val: Option<&Value>) -> u64 {
    match val {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::Object(map)) => {
            json_u64(map.get("rootFsSize")).saturating_add(json_u64(map.get("rwSize")))
        }
        _ => 0,
    }
}

fn parse_created_ts(val: Option<&Value>) -> u64 {
    match val {
        Some(Value::Number(n)) => n.as_i64().map_or(0, |v| v.max(0) as u64),
        _ => 0,
    }
}

pub(crate) fn parse_podman_containers_json(stdout: &str) -> Result<Vec<PodmanContainerEntry>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    let val: Value =
        serde_json::from_str(trimmed).context("Failed to parse podman ps JSON output")?;
    let Some(arr) = val.as_array() else {
        return Err(anyhow!("Unexpected podman ps JSON output: expected array"));
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let names = json_string_vec(obj.get("Names"));
        let name = names.into_iter().next().unwrap_or_default();
        let state = obj
            .get("State")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let running = matches!(
            state.as_str(),
            "running" | "paused" | "restarting" | "stopping"
        );
        let image_id = obj
            .get("ImageID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let size_bytes = parse_container_size(obj.get("Size"));
        let created_ts = parse_created_ts(obj.get("Created"));
        out.push(PodmanContainerEntry {
            id,
            name,
            running,
            image_id,
            size_bytes,
            created_ts,
        });
    }
    Ok(out)
}

pub(crate) fn parse_podman_images_json(stdout: &str) -> Result<Vec<PodmanImageEntry>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    let val: Value =
        serde_json::from_str(trimmed).context("Failed to parse podman images JSON output")?;
    let Some(arr) = val.as_array() else {
        return Err(anyhow!(
            "Unexpected podman images JSON output: expected array"
        ));
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let mut repo_tags = json_string_vec(obj.get("Names"));
        if repo_tags.is_empty() {
            repo_tags = json_string_vec(obj.get("RepoTags"));
        }
        let mut labels = HashMap::new();
        if let Some(Value::Object(map)) = obj.get("Labels") {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    labels.insert(k.clone(), s.to_string());
                }
            }
        }
        let size_bytes = json_u64(obj.get("Size"));
        let created_ts = parse_created_ts(obj.get("Created"));
        out.push(PodmanImageEntry {
            id,
            repo_tags,
            labels,
            size_bytes,
            created_ts,
        });
    }
    Ok(out)
}

pub(crate) async fn load_podman_inventory() -> Result<PodmanInventory> {
    if find_in_path("podman").is_none() {
        return Ok(PodmanInventory::default());
    }
    let mut ps_cmd = Command::new("podman");
    ps_cmd.args(["ps", "-a", "--size", "--format", "json"]);
    let ps_out = run_command_bounded(&mut ps_cmd, PODMAN_CMD_TIMEOUT, PODMAN_JSON_MAX_BYTES)
        .await
        .context("Failed to run 'podman ps'")?;
    if ps_out.timed_out || ps_out.exit_code != Some(0) {
        return Err(anyhow!("'podman ps' failed: {}", ps_out.stderr.trim()));
    }
    let containers = parse_podman_containers_json(&ps_out.stdout)?;

    let mut img_cmd = Command::new("podman");
    img_cmd.args(["images", "--format", "json"]);
    let img_out = run_command_bounded(&mut img_cmd, PODMAN_CMD_TIMEOUT, PODMAN_JSON_MAX_BYTES)
        .await
        .context("Failed to run 'podman images'")?;
    if img_out.timed_out || img_out.exit_code != Some(0) {
        return Err(anyhow!("'podman images' failed: {}", img_out.stderr.trim()));
    }
    let images = parse_podman_images_json(&img_out.stdout)?;

    Ok(PodmanInventory {
        available: true,
        containers,
        images,
    })
}

pub(crate) async fn remove_podman_target(target: &PruneTarget) -> Result<()> {
    let mut cmd = Command::new("podman");
    let label = match target {
        PruneTarget::PodmanContainer { id, name } => {
            cmd.args(["rm", "--", id]);
            format!("container '{name}'")
        }
        PruneTarget::PodmanImage { id, label } => {
            cmd.args(["rmi", "--", id]);
            format!("image '{label}'")
        }
        PruneTarget::Path(_) => return Ok(()),
    };
    let out = run_command_bounded(&mut cmd, PODMAN_CMD_TIMEOUT, 64 * 1024).await?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to remove podman {label}: {}",
            out.stderr.trim()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct PruneOptions {
    pub categories: BTreeSet<SystemCategory>,
    pub older_than: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PruneTarget {
    Path(PathBuf),
    PodmanContainer { id: String, name: String },
    PodmanImage { id: String, label: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PruneItem {
    pub category: SystemCategory,
    pub label: String,
    pub size_bytes: u64,
    pub target: PruneTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiskUsageRow {
    pub category: SystemCategory,
    pub total_count: usize,
    pub active_count: usize,
    pub total_bytes: u64,
    pub reclaimable_count: usize,
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PrunePlan {
    pub items: Vec<PruneItem>,
    pub skipped_active: BTreeMap<SystemCategory, usize>,
    pub empty_parents_to_clean: Vec<PathBuf>,
}

impl PrunePlan {
    pub(crate) fn total_bytes(&self) -> u64 {
        self.items.iter().map(|i| i.size_bytes).sum()
    }
}

#[derive(Debug, Default)]
pub(crate) struct PruneReport {
    pub removed_count: usize,
    pub reclaimed_bytes: u64,
    pub errors: Vec<String>,
}

struct ActiveContext {
    live_sandbox_names: HashSet<String>,
    any_live_qemu: bool,
    live_qemu_run_dirs: HashSet<PathBuf>,
    live_qemu_run_ids: HashSet<String>,
    live_job_output_ids: HashSet<String>,
    running_image_ids: HashSet<String>,
}

fn image_id_matches(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let norm_a = a.strip_prefix("sha256:").unwrap_or(a);
    let norm_b = b.strip_prefix("sha256:").unwrap_or(b);
    if norm_a == norm_b {
        return true;
    }
    let min_len = norm_a.len().min(norm_b.len());
    min_len >= 12 && (norm_a.starts_with(norm_b) || norm_b.starts_with(norm_a))
}

fn is_devacp_container(name: &str) -> bool {
    let trimmed = name.trim_start_matches('/');
    trimmed.starts_with("devacp-agent-")
        || trimmed.starts_with("devacp-sandbox-")
        || trimmed.starts_with("devacp-mcp-")
}

fn is_sandbox_image(img: &PodmanImageEntry) -> bool {
    img.labels.get("devacp.prepared").map(String::as_str) == Some("true")
        || img
            .labels
            .get(crate::container_image::MCP_WORKER_LABEL_KEY)
            .map(String::as_str)
            == Some("true")
        || img.repo_tags.iter().any(|t| {
            t.starts_with("localhost/devacp-prepared:")
                || t.starts_with("localhost/devacp-mcp-worker:")
        })
}

fn is_agent_image(img: &PodmanImageEntry) -> bool {
    img.labels.contains_key("local.devacp.agent")
        || img
            .repo_tags
            .iter()
            .any(|t| t.starts_with("localhost/devacp-agent-"))
}

fn entry_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_symlink() || meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(entry_size_bytes(&entry.path()));
    }
    total
}

fn entry_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path).ok()?.modified().ok()
}

fn passes_age_filter(
    mtime: Option<SystemTime>,
    now: SystemTime,
    older_than: Option<Duration>,
) -> bool {
    let Some(min_age) = older_than else {
        return true;
    };
    let Some(ts) = mtime else {
        return false;
    };
    now.duration_since(ts).is_ok_and(|age| age >= min_age)
}

fn passes_unix_age_filter(created_ts: u64, now: SystemTime, older_than: Option<Duration>) -> bool {
    let Some(min_age) = older_than else {
        return true;
    };
    if created_ts == 0 {
        return false;
    }
    let created = UNIX_EPOCH + Duration::from_secs(created_ts);
    now.duration_since(created).is_ok_and(|age| age >= min_age)
}

fn collect_active_context(paths: &SystemPaths, podman: &PodmanInventory) -> Result<ActiveContext> {
    let mut live_sandbox_names = HashSet::new();
    let mut any_live_qemu = false;
    let mut live_qemu_run_dirs = HashSet::new();
    let mut live_qemu_run_ids = HashSet::new();

    if let Ok(entries) = std::fs::read_dir(&paths.sandboxes_state_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(info) = load_live_runtime_info_from_dir(&dir) {
                live_sandbox_names.insert(name.to_string());
                if let SandboxEndpoint::Qemu { identity_path, .. } = info.endpoint {
                    any_live_qemu = true;
                    if let Some(run_dir) = identity_path.parent() {
                        live_qemu_run_dirs.insert(run_dir.to_path_buf());
                        if let Some(run_name) = run_dir.file_name().and_then(|s| s.to_str())
                            && let Some(run_id) = run_name.strip_prefix("devacp-qemu-")
                        {
                            live_qemu_run_ids.insert(run_id.to_string());
                        }
                    }
                }
            }
        }
    }

    let live_job_output_ids = if paths.sessions_db_path.is_file() {
        let store = SessionStore::open(paths.sessions_db_path.clone()).with_context(|| {
            format!(
                "Failed to open sessions database '{}' to verify active job outputs",
                paths.sessions_db_path.display()
            )
        })?;
        store.list_live_job_output_ids()?
    } else {
        HashSet::new()
    };

    let running_image_ids: HashSet<String> = podman
        .containers
        .iter()
        .filter(|c| c.running && !c.image_id.is_empty())
        .map(|c| c.image_id.clone())
        .collect();

    Ok(ActiveContext {
        live_sandbox_names,
        any_live_qemu,
        live_qemu_run_dirs,
        live_qemu_run_ids,
        live_job_output_ids,
        running_image_ids,
    })
}

struct ScanState {
    rows: BTreeMap<SystemCategory, DiskUsageRow>,
    items: Vec<PruneItem>,
    skipped_active: BTreeMap<SystemCategory, usize>,
    empty_parents_to_clean: Vec<PathBuf>,
}

impl ScanState {
    fn new() -> Self {
        let mut rows = BTreeMap::new();
        for cat in SystemCategory::all() {
            rows.insert(
                cat,
                DiskUsageRow {
                    category: cat,
                    total_count: 0,
                    active_count: 0,
                    total_bytes: 0,
                    reclaimable_count: 0,
                    reclaimable_bytes: 0,
                },
            );
        }
        Self {
            rows,
            items: Vec::new(),
            skipped_active: BTreeMap::new(),
            empty_parents_to_clean: Vec::new(),
        }
    }

    fn record_active(&mut self, cat: SystemCategory, size_bytes: u64) {
        if let Some(row) = self.rows.get_mut(&cat) {
            row.total_count += 1;
            row.active_count += 1;
            row.total_bytes = row.total_bytes.saturating_add(size_bytes);
        }
        *self.skipped_active.entry(cat).or_insert(0) += 1;
    }

    fn record_reclaimable(&mut self, item: PruneItem, age_ok: bool) {
        if let Some(row) = self.rows.get_mut(&item.category) {
            row.total_count += 1;
            row.total_bytes = row.total_bytes.saturating_add(item.size_bytes);
            if age_ok {
                row.reclaimable_count += 1;
                row.reclaimable_bytes = row.reclaimable_bytes.saturating_add(item.size_bytes);
            }
        }
        if age_ok {
            self.items.push(item);
        }
    }
}

fn scan_all(
    paths: &SystemPaths,
    podman: &PodmanInventory,
    older_than: Option<Duration>,
    now: SystemTime,
) -> Result<ScanState> {
    let active = collect_active_context(paths, podman)?;
    let mut state = ScanState::new();

    // 1. JobLogs
    if let Ok(entries) = std::fs::read_dir(&paths.job_outputs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let size = entry_size_bytes(&path);
            if active.live_job_output_ids.contains(name) {
                state.record_active(SystemCategory::JobLogs, size);
            } else {
                let age_ok = passes_age_filter(entry_mtime(&path), now, older_than);
                state.record_reclaimable(
                    PruneItem {
                        category: SystemCategory::JobLogs,
                        label: name.to_string(),
                        size_bytes: size,
                        target: PruneTarget::Path(path),
                    },
                    age_ok,
                );
            }
        }
    }

    // 2. Logs (dead sandboxes + agent build logs)
    if let Ok(entries) = std::fs::read_dir(&paths.sandboxes_state_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(sb_name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if active.live_sandbox_names.contains(sb_name) {
                state.record_active(SystemCategory::Logs, entry_size_bytes(&dir));
                continue;
            }
            let mut saw_any = false;
            if let Ok(files) = std::fs::read_dir(&dir) {
                for f in files.flatten() {
                    let fpath = f.path();
                    let Some(fname) = fpath.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let is_sandbox_log = matches!(
                        fname,
                        "console.log" | "prepare.log" | "qemu.stderr.log" | "runtime.json"
                    ) || (fname.starts_with(".runtime.")
                        && fname.ends_with(".tmp"));
                    if !is_sandbox_log {
                        continue;
                    }
                    saw_any = true;
                    let size = entry_size_bytes(&fpath);
                    let age_ok = passes_age_filter(entry_mtime(&fpath), now, older_than);
                    state.record_reclaimable(
                        PruneItem {
                            category: SystemCategory::Logs,
                            label: format!("sandbox/{sb_name}/{fname}"),
                            size_bytes: size,
                            target: PruneTarget::Path(fpath),
                        },
                        age_ok,
                    );
                }
            }
            if saw_any {
                state.empty_parents_to_clean.push(dir);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.agent_builds_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !path.is_file() || !fname.ends_with(".log") {
                continue;
            }
            let size = entry_size_bytes(&path);
            let age_ok = passes_age_filter(entry_mtime(&path), now, older_than);
            state.record_reclaimable(
                PruneItem {
                    category: SystemCategory::Logs,
                    label: format!("agent-builds/{fname}"),
                    size_bytes: size,
                    target: PruneTarget::Path(path),
                },
                age_ok,
            );
        }
    }

    // 3. Containers
    for c in &podman.containers {
        if !is_devacp_container(&c.name) {
            continue;
        }
        if c.running {
            state.record_active(SystemCategory::Containers, c.size_bytes);
        } else {
            let age_ok = passes_unix_age_filter(c.created_ts, now, older_than);
            state.record_reclaimable(
                PruneItem {
                    category: SystemCategory::Containers,
                    label: c.name.trim_start_matches('/').to_string(),
                    size_bytes: c.size_bytes,
                    target: PruneTarget::PodmanContainer {
                        id: c.id.clone(),
                        name: c.name.trim_start_matches('/').to_string(),
                    },
                },
                age_ok,
            );
        }
    }

    // 4. SandboxImages & AgentImages
    for img in &podman.images {
        let cat = if is_sandbox_image(img) {
            Some(SystemCategory::SandboxImages)
        } else if is_agent_image(img) {
            Some(SystemCategory::AgentImages)
        } else {
            None
        };
        let Some(cat) = cat else {
            continue;
        };
        let in_use = active
            .running_image_ids
            .iter()
            .any(|rid| image_id_matches(rid, &img.id));
        if in_use {
            state.record_active(cat, img.size_bytes);
        } else {
            let short_id: String = img.id.chars().take(12).collect();
            let label = img
                .repo_tags
                .first()
                .cloned()
                .unwrap_or_else(|| short_id.clone());
            let age_ok = passes_unix_age_filter(img.created_ts, now, older_than);
            state.record_reclaimable(
                PruneItem {
                    category: cat,
                    label: label.clone(),
                    size_bytes: img.size_bytes,
                    target: PruneTarget::PodmanImage {
                        id: img.id.clone(),
                        label,
                    },
                },
                age_ok,
            );
        }
    }

    // 5. VmRuns
    if let Ok(entries) = std::fs::read_dir(&paths.vm_runs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !fname.ends_with(".qcow2") {
                continue;
            }
            let size = entry_size_bytes(&path);
            let is_live = active
                .live_qemu_run_ids
                .iter()
                .any(|rid| !rid.is_empty() && fname.contains(rid));
            if is_live {
                state.record_active(SystemCategory::VmRuns, size);
            } else {
                let age_ok = passes_age_filter(entry_mtime(&path), now, older_than);
                state.record_reclaimable(
                    PruneItem {
                        category: SystemCategory::VmRuns,
                        label: format!("runs/{fname}"),
                        size_bytes: size,
                        target: PruneTarget::Path(path),
                    },
                    age_ok,
                );
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.temp_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let is_prep =
                fname.starts_with("devacp-qemu-prep-") || fname.starts_with("devacp-prepare-");
            let is_qemu_run = fname.starts_with("devacp-qemu-") && !is_prep;
            if !is_prep && !is_qemu_run {
                continue;
            }
            let size = entry_size_bytes(&path);
            let mtime = entry_mtime(&path);
            let recent_prep = is_prep
                && older_than.is_none()
                && mtime
                    .and_then(|ts| now.duration_since(ts).ok())
                    .is_some_and(|age| age < RECENT_PREP_GRACE);
            if active.live_qemu_run_dirs.contains(&path) || recent_prep {
                state.record_active(SystemCategory::VmRuns, size);
            } else {
                let age_ok = passes_age_filter(mtime, now, older_than);
                state.record_reclaimable(
                    PruneItem {
                        category: SystemCategory::VmRuns,
                        label: format!("tmp/{fname}"),
                        size_bytes: size,
                        target: PruneTarget::Path(path),
                    },
                    age_ok,
                );
            }
        }
    }

    // 6. VmSnapshots
    if let Ok(entries) = std::fs::read_dir(&paths.vm_snapshots_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !path.is_file() || !fname.starts_with("prepared-") || !fname.contains(".qcow2") {
                continue;
            }
            let size = entry_size_bytes(&path);
            if active.any_live_qemu {
                state.record_active(SystemCategory::VmSnapshots, size);
            } else {
                let age_ok = passes_age_filter(entry_mtime(&path), now, older_than);
                state.record_reclaimable(
                    PruneItem {
                        category: SystemCategory::VmSnapshots,
                        label: fname.to_string(),
                        size_bytes: size,
                        target: PruneTarget::Path(path),
                    },
                    age_ok,
                );
            }
        }
    }

    // 7. VmImages
    if let Ok(entries) = std::fs::read_dir(&paths.vm_images_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let matches_cache = fname.starts_with("qemu-")
                || fname.starts_with("unpacked-")
                || fname.ends_with(".part")
                || fname.ends_with(".tmp");
            if !path.is_file() || !matches_cache {
                continue;
            }
            let size = entry_size_bytes(&path);
            if active.any_live_qemu {
                state.record_active(SystemCategory::VmImages, size);
            } else {
                let age_ok = passes_age_filter(entry_mtime(&path), now, older_than);
                state.record_reclaimable(
                    PruneItem {
                        category: SystemCategory::VmImages,
                        label: fname.to_string(),
                        size_bytes: size,
                        target: PruneTarget::Path(path),
                    },
                    age_ok,
                );
            }
        }
    }

    Ok(state)
}

pub(crate) fn collect_disk_usage(
    paths: &SystemPaths,
    podman: &PodmanInventory,
    now: SystemTime,
) -> Result<Vec<DiskUsageRow>> {
    let state = scan_all(paths, podman, None, now)?;
    Ok(SystemCategory::all()
        .iter()
        .filter_map(|c| state.rows.get(c).cloned())
        .collect())
}

pub(crate) fn build_prune_plan(
    paths: &SystemPaths,
    podman: &PodmanInventory,
    opts: &PruneOptions,
    now: SystemTime,
) -> Result<PrunePlan> {
    let state = scan_all(paths, podman, opts.older_than, now)?;
    let mut items: Vec<PruneItem> = state
        .items
        .into_iter()
        .filter(|i| opts.categories.contains(&i.category))
        .collect();
    items.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.label.cmp(&b.label))
    });
    let skipped_active: BTreeMap<SystemCategory, usize> = state
        .skipped_active
        .into_iter()
        .filter(|(c, _)| opts.categories.contains(c))
        .collect();
    let empty_parents_to_clean = if opts.categories.contains(&SystemCategory::Logs) {
        state.empty_parents_to_clean
    } else {
        Vec::new()
    };
    Ok(PrunePlan {
        items,
        skipped_active,
        empty_parents_to_clean,
    })
}

fn remove_path_target(path: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.is_dir() && !meta.is_symlink() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("Failed to remove directory '{}'", path.display()))
    } else {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to remove file '{}'", path.display()))
    }
}

fn record_prune_outcome(report: &mut PruneReport, item: &PruneItem, res: Result<()>) {
    match res {
        Ok(()) => {
            report.removed_count += 1;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(item.size_bytes);
        }
        Err(err) => {
            report.errors.push(format!(
                "{}: {}: {err:#}",
                item.category.as_str(),
                item.label
            ));
        }
    }
}

fn cleanup_empty_parents(dirs: &[PathBuf]) {
    for dir in dirs {
        if std::fs::read_dir(dir).is_ok_and(|mut it| it.next().is_none()) {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[cfg(test)]
pub(crate) fn execute_prune_plan_sync(
    plan: &PrunePlan,
    mut remove_podman: impl FnMut(&PruneTarget) -> Result<()>,
) -> PruneReport {
    let mut report = PruneReport::default();
    for item in &plan.items {
        let res = match &item.target {
            PruneTarget::Path(p) => remove_path_target(p),
            podman_target => remove_podman(podman_target),
        };
        record_prune_outcome(&mut report, item, res);
    }
    cleanup_empty_parents(&plan.empty_parents_to_clean);
    report
}

pub(crate) async fn execute_prune_plan(plan: &PrunePlan) -> PruneReport {
    let mut report = PruneReport::default();
    for item in &plan.items {
        let res = match &item.target {
            PruneTarget::Path(p) => remove_path_target(p),
            podman_target => remove_podman_target(podman_target).await,
        };
        record_prune_outcome(&mut report, item, res);
    }
    cleanup_empty_parents(&plan.empty_parents_to_clean);
    report
}

#[cfg(test)]
#[path = "../tests/unit/system.rs"]
mod tests;
