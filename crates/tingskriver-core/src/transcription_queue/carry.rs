//! Carry confirmed speaker names and corrections from the current version of
//! a meeting to a fresh rerun, and mark a truncated rerun as rejected.

use serde_json::{json, Value};

use crate::transcript_merge::reconcile::{
    is_truncated, reconcile_speakers_reserving, transfer_corrections, Correction, SpeakerSpan,
};
use crate::transcript_merge::NUMBERED_SPEAKER_PREFIX;

/// What the user has done to the version a rerun is compared with.
pub(super) struct Previous<'a> {
    pub job_id: &'a str,
    pub result: &'a Value,
    pub corrections: &'a [Correction],
    pub names: &'a [(usize, String)],
}

fn number(label: &str) -> Option<usize> {
    label
        .strip_prefix(NUMBERED_SPEAKER_PREFIX)?
        .strip_prefix(' ')?
        .parse()
        .ok()
}

fn segments(result: &Value) -> &[Value] {
    result["segments"].as_array().map_or(&[], Vec::as_slice)
}

fn text(result: &Value) -> String {
    segments(result)
        .iter()
        .filter_map(|s| s["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the segment's speaker is numbered: the system track always is, the
/// microphone only in a version of a meeting held in one room.
fn is_numbered(result: &Value, segment: &Value) -> bool {
    segment["source"] == "system" || result["inRoom"] == true
}

/// Keeps the two tracks apart when speakers are matched by time: people on
/// both can talk at once, and they are never the same speaker.
const SYSTEM_TIMELINE: u64 = 1 << 62;

fn range(segment: &Value) -> (u64, u64) {
    (
        segment["startMs"].as_u64().unwrap_or(0),
        segment["endMs"].as_u64().unwrap_or(0),
    )
}

fn spans(result: &Value) -> Vec<SpeakerSpan> {
    segments(result)
        .iter()
        .filter(|s| is_numbered(result, s))
        .filter_map(|s| {
            let (start_ms, slut_ms) = range(s);
            let timeline = if s["source"] == "system" {
                SYSTEM_TIMELINE
            } else {
                0
            };
            Some(SpeakerSpan {
                start_ms: start_ms.saturating_add(timeline),
                slut_ms: slut_ms.saturating_add(timeline),
                nummer: number(s["speaker"].as_str()?)?,
            })
        })
        .collect()
}

/// Renumber the new speakers to match `previous`, apply the user's
/// corrections, and add a `rejected` entry if the text was cut short. The
/// result stays a stored version in both cases.
pub(super) fn apply(previous: &Previous, new: &mut Value) {
    let old_spans = spans(previous.result);
    let reserved: Vec<usize> = previous
        .names
        .iter()
        .map(|(n, _)| *n)
        .chain(previous.corrections.iter().map(|c| c.nummer))
        .collect();
    let mapping = reconcile_speakers_reserving(&old_spans, &spans(new), &reserved);
    let ranges: Vec<_> = segments(new)
        .iter()
        .filter(|s| is_numbered(new, s))
        .map(range)
        .collect();
    let mut transferred = transfer_corrections(previous.corrections, &ranges).into_iter();
    let in_room = new["inRoom"] == true;
    if let Some(list) = new["segments"].as_array_mut() {
        for segment in list
            .iter_mut()
            .filter(|s| in_room || s["source"] == "system")
        {
            let corrected = transferred.next().flatten();
            let current = segment["speaker"].as_str().and_then(number);
            if let Some(n) = corrected.or_else(|| current.map(|n| mapping[&n])) {
                segment["speaker"] = json!(format!("{NUMBERED_SPEAKER_PREFIX} {n}"));
                segment["speakersMissing"] = json!(false);
            }
        }
    }
    if is_truncated(&text(previous.result), &text(new)) {
        new["rejected"] = json!({
            "reason": "truncated",
            "message": crate::strings::TRANSCRIPT_TRUNCATED,
            "previousJobId": previous.job_id,
        });
    }
}
