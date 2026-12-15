use super::{BgTaskSnapshot, WaitReason, Waited, WatchJob};
use crate::capture::{Facts, Slot};

pub struct BashWatchFacts {
    pub task_id: String,
    pub state: String,
    pub exit_code: Option<i64>,
    pub started_at: u64,
    pub watch_end: &'static str,
    pub scan_incomplete: bool,
    pub output_dropped: bool,
    pub command: Option<String>,
    pub command_omitted: bool,
    pub matched: Option<MaskedMatch>,
}

pub struct MaskedMatch {
    pub text: String,
    pub offset: u64,
    pub stream: Option<&'static str>,
}

pub(super) fn store(slot: &Slot, watch: &WatchJob, snapshot: &BgTaskSnapshot, waited: &mut Waited) {
    let mut command = watch.registry.masked_watch_metadata(
        &watch.task_id,
        &watch.session,
        &snapshot.info.command,
    );
    // Measure the masked text, not the withheld input. Escaping and other
    // detail members are budgeted by the body builder.
    let command_omitted = command
        .as_ref()
        .is_some_and(|text| text.len() > slot.detail_limit());
    if command_omitted {
        command = None;
    }
    let matched = waited.masked_match.take().zip(waited.matched.as_ref()).map(
        |(text, (_, offset, stream))| MaskedMatch {
            text,
            offset: *offset,
            stream: *stream,
        },
    );
    slot.store(Facts::BashWatch(BashWatchFacts {
        task_id: snapshot.info.task_id.clone(),
        state: super::status_name(&snapshot.info.status),
        exit_code: snapshot.exit_code,
        started_at: snapshot.info.started_at,
        watch_end: match waited.reason {
            WaitReason::Matched => "matched",
            WaitReason::Exited => "finished",
            WaitReason::Timeout => "wait_timeout",
        },
        scan_incomplete: waited.scan_incomplete || waited.output_skipped,
        output_dropped: waited.output_skipped,
        command,
        command_omitted,
        matched,
    }));
}
