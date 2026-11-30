use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::auth::AuthContext;

pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEntry {
    pub seq: u64,
    pub timestamp_unix_ms: u64,
    pub event: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_fingerprint: Option<String>,
    pub details: serde_json::Value,
    pub prev_hash: String,
    pub entry_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditTailReport {
    pub enabled: bool,
    pub path: Option<String>,
    pub chain_valid: bool,
    pub total_entries: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub entries: Vec<AuditEntry>,
}

fn canonicalize_json(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        serde_json::Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonicalize_json).collect();
            format!("[{}]", parts.join(","))
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&str, &serde_json::Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonicalize_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn format_sha256_hex(bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

#[allow(clippy::too_many_arguments)]
pub fn compute_entry_hash(
    seq: u64,
    timestamp_unix_ms: u64,
    event: &str,
    outcome: &str,
    actor_role: Option<&str>,
    actor_fingerprint: Option<&str>,
    details: &serde_json::Value,
    prev_hash: &str,
) -> String {
    let payload = format!(
        "{{\"seq\":{},\"timestamp_unix_ms\":{},\"event\":{},\"outcome\":{},\"actor_role\":{},\"actor_fingerprint\":{},\"details\":{},\"prev_hash\":{}}}",
        seq,
        timestamp_unix_ms,
        serde_json::to_string(event).unwrap_or_default(),
        serde_json::to_string(outcome).unwrap_or_default(),
        serde_json::to_string(&actor_role).unwrap_or_else(|_| "null".to_string()),
        serde_json::to_string(&actor_fingerprint).unwrap_or_else(|_| "null".to_string()),
        canonicalize_json(details),
        serde_json::to_string(prev_hash).unwrap_or_default(),
    );
    format_sha256_hex(payload.as_bytes())
}

pub fn verify_audit_chain(entries: &[AuditEntry]) -> Result<(), String> {
    let mut expected_prev = GENESIS_PREV_HASH.to_string();

    for (expected_seq, entry) in (1u64..).zip(entries.iter()) {
        if entry.seq != expected_seq {
            return Err(format!(
                "sequence mismatch: expected seq {}, found {}",
                expected_seq, entry.seq
            ));
        }
        if entry.prev_hash != expected_prev {
            return Err(format!(
                "chain break at seq {}: expected prev_hash {}, found {}",
                entry.seq, expected_prev, entry.prev_hash
            ));
        }
        let expected_hash = compute_entry_hash(
            entry.seq,
            entry.timestamp_unix_ms,
            &entry.event,
            &entry.outcome,
            entry.actor_role.as_deref(),
            entry.actor_fingerprint.as_deref(),
            &entry.details,
            &entry.prev_hash,
        );
        if entry.entry_hash != expected_hash {
            return Err(format!(
                "hash mismatch at seq {}: expected {}, found {}",
                entry.seq, expected_hash, entry.entry_hash
            ));
        }
        expected_prev = entry.entry_hash.clone();
    }

    Ok(())
}

fn read_entries_from_file(path: &Path) -> Result<Vec<AuditEntry>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = File::open(path).map_err(|e| format!("failed opening audit log: {e}"))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|e| format!("failed reading audit line {}: {e}", idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: AuditEntry = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid JSON on audit line {}: {e}", idx + 1))?;
        entries.push(entry);
    }
    Ok(entries)
}

pub fn verify_audit_file(path: &Path) -> Result<usize, String> {
    let entries = read_entries_from_file(path)?;
    verify_audit_chain(&entries)?;
    Ok(entries.len())
}

struct AuditFileState {
    writer: BufWriter<File>,
    next_seq: u64,
    prev_hash: String,
}

pub struct AuditSink {
    path: Option<PathBuf>,
    state: Option<Mutex<AuditFileState>>,
}

impl AuditSink {
    pub fn noop() -> Self {
        Self {
            path: None,
            state: None,
        }
    }

    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }

        let existing = read_entries_from_file(&path)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
        verify_audit_chain(&existing)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;

        let (next_seq, prev_hash) = match existing.last() {
            Some(last) => (last.seq + 1, last.entry_hash.clone()),
            None => (1, GENESIS_PREV_HASH.to_string()),
        };

        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path: Some(path),
            state: Some(Mutex::new(AuditFileState {
                writer: BufWriter::new(file),
                next_seq,
                prev_hash,
            })),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.state.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn record(
        &self,
        event: &str,
        outcome: &str,
        actor: Option<&AuthContext>,
        details: serde_json::Value,
    ) {
        let Some(lock) = &self.state else {
            return;
        };
        let Ok(mut guard) = lock.lock() else {
            tracing::error!(event, "audit sink mutex poisoned");
            return;
        };

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let seq = guard.next_seq;
        let prev_hash = guard.prev_hash.clone();
        let actor_role = actor.map(|a| a.role.as_str().to_string());
        let actor_fingerprint = actor.and_then(|a| a.actor_fingerprint.clone());

        let entry_hash = compute_entry_hash(
            seq,
            now_ms,
            event,
            outcome,
            actor_role.as_deref(),
            actor_fingerprint.as_deref(),
            &details,
            &prev_hash,
        );

        let entry = AuditEntry {
            seq,
            timestamp_unix_ms: now_ms,
            event: event.to_string(),
            outcome: outcome.to_string(),
            actor_role,
            actor_fingerprint,
            details,
            prev_hash,
            entry_hash: entry_hash.clone(),
        };

        match serde_json::to_string(&entry) {
            Ok(line) => {
                if let Err(err) = writeln!(guard.writer, "{line}").and_then(|()| guard.writer.flush())
                {
                    tracing::error!(%err, event, seq, "failed persisting durable audit entry");
                    return;
                }
                guard.next_seq = seq + 1;
                guard.prev_hash = entry_hash;
            }
            Err(err) => {
                tracing::error!(%err, event, "failed serializing audit entry");
            }
        }
    }

    pub fn read_tail_and_verify(&self, limit: usize) -> AuditTailReport {
        let Some(path) = &self.path else {
            return AuditTailReport {
                enabled: false,
                path: None,
                chain_valid: true,
                total_entries: 0,
                error: None,
                entries: Vec::new(),
            };
        };

        let path_str = Some(path.to_string_lossy().to_string());
        if let Some(lock) = &self.state {
            if let Ok(mut guard) = lock.lock() {
                let _ = guard.writer.flush();
            }
        }

        let entries = match read_entries_from_file(path) {
            Ok(list) => list,
            Err(err) => {
                return AuditTailReport {
                    enabled: true,
                    path: path_str,
                    chain_valid: false,
                    total_entries: 0,
                    error: Some(err),
                    entries: Vec::new(),
                };
            }
        };

        let total = entries.len();
        let (chain_valid, error) = match verify_audit_chain(&entries) {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err)),
        };

        let capped = limit.clamp(1, 500);
        let start = total.saturating_sub(capped);
        AuditTailReport {
            enabled: true,
            path: path_str,
            chain_valid,
            total_entries: total,
            error,
            entries: entries[start..].to_vec(),
        }
    }
}
