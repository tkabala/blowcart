//! Play sessions: sending the queued ones to RomM.

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;

use crate::config::{self, Config};
use crate::romm::{Ingest, Romm, SessionEntry};
use crate::state::{PendingSession, State};

/// RomM takes a batch of sessions per request; keep each one modest.
const CHUNK: usize = 100;

/// How a `send_pending` run went. Rejected sessions stay queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendReport {
    pub sent: usize,
    pub failed: usize,
}

/// `1970-01-01T00:00:00.000Z` style text for a Unix time in milliseconds.
pub fn rfc3339_ms(unix_ms: i64) -> String {
    let t = if unix_ms >= 0 {
        UNIX_EPOCH + Duration::from_millis(unix_ms as u64)
    } else {
        UNIX_EPOCH - Duration::from_millis(unix_ms.unsigned_abs())
    };
    humantime::format_rfc3339_millis(t).to_string()
}

/// This machine's id at RomM: the stored one, or a fresh registration
/// (saved to the config so it happens once).
pub fn device_id(cfg: &mut Config, cfg_path: &Path, romm: &Romm) -> Result<String> {
    if let Some(id) = &cfg.romm.device_id {
        return Ok(id.clone());
    }
    let name = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "blowcart".to_string());
    let id = romm.register_device(&name)?;
    cfg.romm.device_id = Some(id.clone());
    config::save(cfg_path, cfg)?;
    Ok(id)
}

fn entry(s: &PendingSession) -> SessionEntry {
    SessionEntry {
        rom_id: s.rom_id,
        start_time: rfc3339_ms(s.start_ms),
        end_time: rfc3339_ms(s.end_ms),
        duration_ms: (s.end_ms - s.start_ms).max(0) as u64,
    }
}

/// Sends every queued session. Accepted ones (created or duplicate) leave
/// the queue; rejected ones stay with RomM's reason. A request that fails
/// as a whole returns `Err` and leaves the queue as it was.
pub fn send_pending(state: &mut State, romm: &Romm, device_id: Option<&str>) -> Result<SendReport> {
    send_with(state, &mut |s| romm.play_sessions(device_id, s))
}

fn send_with(
    state: &mut State,
    send: &mut dyn FnMut(&[SessionEntry]) -> Result<Vec<Ingest>>,
) -> Result<SendReport> {
    let mut report = SendReport { sent: 0, failed: 0 };
    for chunk in state.pending_sessions()?.chunks(CHUNK) {
        let entries: Vec<SessionEntry> = chunk.iter().map(entry).collect();
        let results = send(&entries)?;
        for (i, s) in chunk.iter().enumerate() {
            match results.get(i) {
                Some(Ingest::Created | Ingest::Duplicate) => {
                    state.session_sent(s.id)?;
                    report.sent += 1;
                }
                Some(Ingest::Error(e)) => {
                    state.session_failed(s.id, e)?;
                    report.failed += 1;
                }
                None => {
                    state.session_failed(s.id, "RomM sent no result for this session")?;
                    report.failed += 1;
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    fn state_with(n: usize) -> (tempfile::TempDir, State) {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        for i in 0..n {
            st.queue_session(7, i as i64 * 1000, i as i64 * 1000 + 60_000)
                .unwrap();
        }
        (dir, st)
    }

    #[test]
    fn rfc3339_epoch() {
        assert_eq!(rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_ms(1_500), "1970-01-01T00:00:01.500Z");
    }

    #[test]
    fn sends_in_chunks_of_100() {
        let (_d, mut st) = state_with(250);
        let mut sizes = Vec::new();
        let r = send_with(&mut st, &mut |s| {
            sizes.push(s.len());
            Ok(s.iter().map(|_| Ingest::Created).collect())
        })
        .unwrap();
        assert_eq!(sizes, vec![100, 100, 50]);
        assert_eq!(
            r,
            SendReport {
                sent: 250,
                failed: 0
            }
        );
        assert!(st.pending_sessions().unwrap().is_empty());
    }

    #[test]
    fn accepted_leave_and_errors_stay_with_detail() {
        let (_d, mut st) = state_with(3);
        let r = send_with(&mut st, &mut |s| {
            assert_eq!(s[0].duration_ms, 60_000);
            assert_eq!(s[1].start_time, "1970-01-01T00:00:01.000Z");
            Ok(vec![
                Ingest::Created,
                Ingest::Error("rom gone".into()),
                Ingest::Duplicate,
            ])
        })
        .unwrap();
        assert_eq!(r, SendReport { sent: 2, failed: 1 });
        let left = st.pending_sessions().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].last_error.as_deref(), Some("rom gone"));
    }

    #[test]
    fn transport_error_leaves_everything() {
        let (_d, mut st) = state_with(2);
        let r = send_with(&mut st, &mut |_| Err(anyhow!("down")));
        assert!(r.is_err());
        let left = st.pending_sessions().unwrap();
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|s| s.last_error.is_none()));
    }

    #[test]
    fn short_result_list_marks_missing_as_failed() {
        let (_d, mut st) = state_with(2);
        let r = send_with(&mut st, &mut |_| Ok(vec![Ingest::Created])).unwrap();
        assert_eq!(r, SendReport { sent: 1, failed: 1 });
        assert_eq!(st.pending_sessions().unwrap().len(), 1);
    }
}
