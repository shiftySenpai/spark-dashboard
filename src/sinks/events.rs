//! The JSONL event file: every event the host reported, on disk, next to the
//! dashboard document.
//!
//! One JSON object per line, in the same envelope the HEC event path sends
//! (`time`, `host`, `source`, `sourcetype`, `event`) minus the `index`, because
//! an index is a Splunk routing decision and this file has no Splunk in it. Two
//! consequences worth stating: a forwarder can tail this file with an HEC-format
//! input and no transformation, and the record an operator greps for is the
//! record Splunk got.
//!
//! It carries **events**, not metric samples — those are the store's job — so the
//! three families are the GPU throttle/thermal/power events, the engine
//! model-identity records (once per distinct model per endpoint), and this
//! process's startup record. Engine *log lines* stay out: they have their own
//! opt-in path (`--enable-log-viewer`, and the `spark_dashboard_engine_log`
//! sourcetype when HEC is configured), and a container's whole stdout is a
//! different animal from the discrete occurrences this file is for.
//!
//! The repeating-throttle problem is solved upstream, in the producer
//! ([`crate::metrics::gpu::dedup_repeating`]), not here: a throttle reason that
//! stays asserted for ten minutes is one event, and that single change shrinks
//! this file, the HEC stream, and the Splunk index at the same time.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::Value;

use crate::hec;
use crate::metrics::MetricsSnapshot;

pub struct EventsFile {
    path: PathBuf,
    max_bytes: u64,
    generations: usize,
    file: File,
    bytes: u64,
    /// Endpoints whose last-written model signature is remembered, so a model
    /// identity is recorded when it changes rather than once per second.
    known_models: Vec<(String, String)>,
    startup_written: bool,
}

impl EventsFile {
    /// Opens (creating, mode `0600`) the live file. It joins `hec.json` and
    /// `engine-keys.json` at `0600` even though events carry no secret — the
    /// state directory should read uniformly to anyone auditing it.
    pub fn open(path: &Path, max_bytes: u64, generations: usize) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        restrict_owner(path);
        let bytes = file.metadata()?.len();
        Ok(Self {
            path: path.to_path_buf(),
            max_bytes: max_bytes.max(1),
            generations: generations.min(20),
            file,
            bytes,
            known_models: Vec::new(),
            startup_written: false,
        })
    }

    /// Bytes in the live file. Rotated generations are excluded: their count is
    /// bounded by the rotation, so the number the operator watches is this one.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Append whatever this tick reported. Returns without writing anything when
    /// the snapshot carried nothing, which is the common case — an idle host
    /// appends zero lines and the file's mtime stops moving.
    pub fn write_snapshot(
        &mut self,
        snapshot: &MetricsSnapshot,
        host: &str,
    ) -> std::io::Result<()> {
        let ts = snapshot.timestamp_ms;
        let mut lines: Vec<Value> = Vec::new();

        if !self.startup_written {
            self.startup_written = true;
            lines.push(hec::build_startup_event(host, None, "", ts));
        }

        for event in &snapshot.gpu_events {
            lines.push(hec::build_gpu_event(event, host, ""));
        }

        for engine in &snapshot.engines {
            let Some(record) = hec::build_engine_model_event(engine, host, "", ts) else {
                continue;
            };
            let signature = hec::model_signature(engine);
            if signature.is_empty() {
                continue;
            }
            let entry = (engine.endpoint.clone(), signature);
            if self.known_models.contains(&entry) {
                continue;
            }
            self.known_models.push(entry);
            lines.push(record);
        }

        if lines.is_empty() {
            return Ok(());
        }

        let mut buffer: Vec<u8> = Vec::new();
        for mut line in lines {
            if let Some(object) = line.as_object_mut() {
                // No index: this file is not routed anywhere.
                object.remove("index");
            }
            serde_json::to_writer(&mut buffer, &line).map_err(std::io::Error::other)?;
            buffer.push(b'\n');
        }
        self.file.write_all(&buffer)?;
        self.file.flush()?;
        self.bytes += buffer.len() as u64;

        if self.bytes >= self.max_bytes {
            self.rotate()?;
        }
        Ok(())
    }

    /// `events.jsonl` → `events.jsonl.1.gz`, shifting the older generations and
    /// dropping whatever falls off the end. Gzip because these lines are
    /// repetitive JSON and the whole point of rotating is to spend less disk.
    fn rotate(&mut self) -> std::io::Result<()> {
        self.file.flush()?;

        for generation in (0..self.generations).rev() {
            let older = self.generation_path(generation);
            if generation == self.generations - 1 {
                let _ = std::fs::remove_file(&older);
                continue;
            }
            if older.exists() {
                std::fs::rename(&older, self.generation_path(generation + 1))?;
            }
        }

        let mut live = File::open(&self.path)?;
        let target = std::fs::File::create(self.generation_path(0))?;
        let mut encoder = GzEncoder::new(target, Compression::default());
        std::io::copy(&mut live, &mut encoder)?;
        encoder.finish()?;
        // Truncate in place rather than deleting: a `tail` sitting on the inode
        // keeps working, the append handle stays valid, and the file's name
        // never disappears out from under anything watching it.
        self.file.set_len(0)?;
        self.bytes = 0;
        restrict_owner(&self.generation_path(0));
        Ok(())
    }

    fn generation_path(&self, generation: usize) -> PathBuf {
        PathBuf::from(format!("{}.{}.gz", self.path.display(), generation + 1))
    }
}

#[cfg(unix)]
fn restrict_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
fn restrict_owner(_path: &Path) {}
