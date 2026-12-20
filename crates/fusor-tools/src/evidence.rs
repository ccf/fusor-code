//! One live attempt's observation ids. Only the text displayed by a tool is
//! citable, never an ellipsis, truncation note, line number or an unseen blob.
//! The bounded book retains references, not a second copy of the text.

use std::path::Path;
use std::sync::{Arc, Mutex};

use fusor_protocol::evidence::{Command, FileIdentity, Observation};
use fusor_protocol::{LogEvent, Timestamp};
use fusor_store::{SessionId, SessionStore};

use crate::{ToolCtx, ToolOutput, lock, truncate_chars};

/// The root was approved by the session. A more specific rule on a child can
/// still deny it or require separate approval. Skip those entries instead of
/// disclosing their names in a search of a parent directory.
#[derive(Debug)]
struct SearchScope {
    policy: Arc<fusor_policy::Policy>,
    cwd: std::path::PathBuf,
    tool: &'static str,
    root: std::path::PathBuf,
}

impl fusor_policy::IgnoredPaths for SearchScope {
    fn is_ignored(&self, path: &Path) -> bool {
        if path == self.root {
            return self
                .policy
                .ignored
                .as_ref()
                .is_some_and(|m| m.is_ignored(path));
        }
        let Some(path) = path.to_str() else {
            return true;
        };
        let input = serde_json::json!({"path":path});
        let call = fusor_policy::ToolCall {
            tool: self.tool,
            input: &input,
            cwd: &self.cwd,
        };
        !matches!(
            fusor_policy::evaluate(&self.policy, &call),
            fusor_protocol::Decision::Allow
        )
    }
}

impl ToolCtx {
    pub(crate) fn search_exclusions(
        &self,
        tool: &'static str,
        root: &Path,
    ) -> Option<Arc<dyn fusor_policy::IgnoredPaths>> {
        let Some(policy) = &self.scout_search else {
            return self.ignored.clone();
        };
        Some(Arc::new(SearchScope {
            policy: policy.clone(),
            cwd: lock(&self.cwd).clone(),
            tool,
            root: root.to_path_buf(),
        }))
    }
}

/// Reserve room for a header with line numbers, or just the observation
/// id at low caps. The session must never recut an already recorded excerpt.
pub(crate) fn body_cap(cap: usize) -> usize {
    cap.saturating_sub(if cap >= 192 { 96 } else { 24 })
}

pub struct EvidenceBook {
    attempt: String,
    pub(crate) max_bytes: u64,
    max_count: usize,
    saved: Mutex<Saved>,
}

#[derive(Default)]
struct Saved {
    session: Option<(Arc<SessionStore>, SessionId)>,
    observations: Vec<Observation>,
    bytes: u64,
    full: bool,
}

impl EvidenceBook {
    /// Bound both the number of records and their combined text and metadata.
    pub fn new(attempt: String, max_bytes: u64, max_count: usize) -> Self {
        Self {
            attempt,
            max_bytes,
            max_count,
            saved: Mutex::default(),
        }
    }

    pub fn observations(&self) -> Vec<Observation> {
        let saved = lock(&self.saved);
        let mut records = saved.observations.clone();
        if saved.full
            && let Some(last) = records.last_mut()
        {
            last.omissions
                .push("further observations omitted at evidence limit".into());
        }
        records
    }

    /// Read the entire saved excerpt, including the store's digest check. No
    /// model-supplied path or blob reference is ever opened here.
    pub fn text(&self, id: &str) -> Option<String> {
        let (store, session, body) = {
            let saved = lock(&self.saved);
            let (store, session) = saved.session.as_ref()?;
            let record = saved.observations.iter().find(|o| o.id == id)?;
            (store.clone(), *session, record.body.clone())
        };
        String::from_utf8(store.get_blob(&session, &body, None).ok()?).ok()
    }

    /// Record before giving the scout an id. A failed save can't lead to an
    /// unchecked quote being presented as evidence.
    pub(crate) fn record(
        &self,
        ctx: &ToolCtx,
        mut sample: Sample,
        mut out: ToolOutput,
    ) -> ToolOutput {
        let mut saved = lock(&self.saved);
        let (_, session) = saved
            .session
            .get_or_insert_with(|| (ctx.store.clone(), *ctx.lock.id()));
        if session != ctx.lock.id() {
            return ToolOutput::error("scout evidence belongs to another attempt");
        }
        let scanner = ctx
            .scanner()
            .cloned()
            .unwrap_or_else(fusor_secrets::Scanner::empty);
        sample.source = scanner.redact(&sample.source).text;
        if let Some(c) = &mut sample.command {
            c.directory = scanner.redact(&c.directory).text;
        }
        sample.redact(&scanner);
        out.content = scanner.redact(&out.content).text;
        if !sample.lossy_lines.is_empty() {
            sample
                .omissions
                .push("invalid UTF-8 replaced, affected lines cannot be quoted".into());
        }
        if sample.text.contains("[redacted: ") {
            sample
                .omissions
                .push("text contains redaction markers".into());
        }
        let id = format!("{}e{}", self.attempt, saved.observations.len() + 1);
        let count = sample.text.lines().count() as u32;
        let end_line = if count == 0 {
            0
        } else {
            sample.start_line.saturating_add(count - 1)
        };
        let size = sample.text.len()
            + sample.source.len()
            + sample.command.as_ref().map_or(0, |c| c.directory.len())
            + (sample.cut_after.len() + sample.lossy_lines.len()) * size_of::<u32>();
        if saved.observations.len() >= self.max_count
            || saved.bytes.saturating_add(size as u64) > self.max_bytes
        {
            saved.full = true;
            out.content
                .insert_str(0, "[evidence limit reached, not citable]\n");
            return out;
        }
        let Ok(body) = ctx.store.put_blob(&ctx.lock, sample.text.as_bytes()) else {
            return ToolOutput::error("could not store scout evidence");
        };
        let record = Box::new(Observation {
            id: id.clone(),
            source: sample.source,
            time: Timestamp::now(),
            body,
            start_line: sample.start_line,
            end_line,
            cut_after: sample.cut_after,
            lossy_lines: sample.lossy_lines,
            omissions: sample.omissions,
            stale: false,
            file: sample.file,
            command: sample.command,
        });
        let event = LogEvent::ScoutObservation {
            observation: record.clone(),
        };
        if ctx.store.append(&ctx.lock, &event).is_err() {
            return ToolOutput::error("could not log scout evidence");
        }
        let partial = if record.omissions.is_empty() {
            ""
        } else {
            ", incomplete"
        };
        let range = if count == 0 {
            "no lines".into()
        } else {
            format!("lines {}-{end_line}", record.start_line)
        };
        let header = if ctx.cap_chars >= 192 {
            format!("[evidence {id}, {range}{partial}]\n")
        } else {
            format!("[{id}]\n")
        };
        out.content.insert_str(0, &header);
        saved.bytes += size as u64;
        saved.observations.push(*record);
        out
    }

    pub(crate) fn search(
        &self,
        ctx: &ToolCtx,
        source: String,
        matches: &[u8],
        mut notes: String,
    ) -> ToolOutput {
        let scanner = ctx
            .scanner()
            .cloned()
            .unwrap_or_else(fusor_secrets::Scanner::empty);
        // Redact the whole listing as bytes first. A multi-line secret
        // can change which displayed line holds an invalid sequence.
        let mut redactor = scanner.stream_without_hits();
        let mut bytes = redactor.push(matches);
        bytes.extend(redactor.finish().0);
        let matches = String::from_utf8_lossy(&bytes);
        let shown = truncate_chars(&matches, body_cap(ctx.cap_chars));
        let mut sample = Sample::new(source);
        sample.omissions.push(
            "partial search, permission and ignore filters may omit paths, cannot prove absence"
                .into(),
        );
        if shown.len() < matches.len() || !notes.is_empty() {
            sample
                .omissions
                .push("search results cut or unreadable".into());
        }
        if shown.len() < matches.len() {
            notes.push_str("\n[search output cut]");
        }
        if matches.is_empty() && notes.is_empty() {
            notes.push_str("No files found");
        }
        sample.push_decoded(&bytes, shown, 0);
        // A search lists separate hits. They need not even be in the same file.
        sample.cut_after = (1..shown.lines().count() as u32).collect();
        // Keep notices outside the evidence and keep them from pushing the
        // excerpt past the cap, where the session would cut it again.
        let note_room = body_cap(ctx.cap_chars).saturating_sub(shown.chars().count());
        let notes = truncate_chars(&notes, note_room);
        let out = ToolOutput::ok(format!("{shown}{notes}"));
        self.record(ctx, sample, out)
    }
}

/// Tool-owned text and boundaries, kept separately from the display
/// annotations. Recognizing markers in untrusted text would allow forgery.
pub(crate) struct Sample {
    pub source: String,
    pub text: String,
    pub start_line: u32,
    pub cut_after: Vec<u32>,
    pub lossy_lines: Vec<u32>,
    pub omissions: Vec<String>,
    pub file: Option<FileIdentity>,
    pub command: Option<Command>,
}

impl Sample {
    pub fn new(source: String) -> Self {
        Self {
            source,
            text: String::new(),
            start_line: 1,
            cut_after: Vec::new(),
            lossy_lines: Vec::new(),
            omissions: Vec::new(),
            file: None,
            command: None,
        }
    }

    /// Decoding or joining excerpts can expose a match that was absent
    /// in the byte stream. A final redaction that joins lines must move
    /// the loss and cut markers with them, including on an offset page.
    fn redact(&mut self, scanner: &fusor_secrets::Scanner) {
        let redacted = scanner.redact(&self.text);
        if !redacted.hits.is_empty() {
            let mut hits = redacted.hits.iter().peekable();
            let mut removed = Vec::new();
            for (i, (at, _)) in self.text.match_indices('\n').enumerate() {
                while hits.peek().is_some_and(|hit| hit.end <= at) {
                    hits.next();
                }
                if hits.peek().is_some_and(|hit| hit.start <= at) {
                    removed.push(i as u32);
                }
            }
            for lines in [&mut self.lossy_lines, &mut self.cut_after] {
                for line in lines.iter_mut() {
                    *line -= removed.partition_point(|&i| i < *line - self.start_line) as u32;
                }
                lines.dedup();
            }
        }
        self.text = redacted.text;
    }

    /// Append the visible part of a lossy decode. `skipped` counts bytes
    /// in the decoded string before `shown` (for a retained command tail).
    /// Track only replacements from invalid input, never a literal U+FFFD.
    pub(crate) fn push_decoded(&mut self, bytes: &[u8], shown: &str, skipped: usize) {
        if shown.contains(char::REPLACEMENT_CHARACTER) {
            let mut line = self.start_line + self.text.matches('\n').count() as u32;
            let mut decoded = 0;
            let mut counted = 0;
            for chunk in bytes.utf8_chunks() {
                decoded += chunk.valid().len();
                if chunk.invalid().is_empty() || decoded >= skipped + shown.len() {
                    break;
                }
                if let Some(at) = decoded.checked_sub(skipped) {
                    line += shown[counted..at].matches('\n').count() as u32;
                    if self.lossy_lines.last() != Some(&line) {
                        self.lossy_lines.push(line);
                    }
                    counted = at;
                }
                decoded += char::REPLACEMENT_CHARACTER.len_utf8();
            }
        }
        self.text.push_str(shown);
    }

    pub fn command(command: &str, cwd: &Path, exit: Option<i32>, dropped_bytes: u64) -> Self {
        let mut sample = Self::new(command.to_owned());
        sample.command = Some(Command {
            directory: cwd.to_string_lossy().into_owned(),
            exit,
            dropped_bytes,
        });
        if dropped_bytes > 0 {
            sample
                .omissions
                .push(format!("{dropped_bytes} bytes dropped from storage"));
        }
        sample
    }
}
