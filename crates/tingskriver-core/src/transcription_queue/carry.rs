//! Carry confirmed speaker names and corrections from the current version of
//! a meeting to a fresh rerun, and mark a truncated rerun as rejected.

use serde_json::{json, Value};

use crate::transcript_merge::reconcile::{
    is_truncated, reconcile_speakers_reserving, transfer_corrections, Correction, SpeakerSpan,
};
use crate::transcript_merge::{Kilde, NUMBERED_SPEAKER_PREFIX};

/// What the user has done to the version a rerun is compared with.
pub(super) struct Previous<'a> {
    pub job_id: &'a str,
    pub result: &'a Value,
    pub corrections: &'a [(Kilde, Correction)],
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
fn is_numbered(in_room: bool, segment: &Value) -> bool {
    in_room || source(segment) == Kilde::System
}

fn in_room(result: &Value) -> bool {
    result["inRoom"] == true
}

fn source(segment: &Value) -> Kilde {
    if segment["source"] == Kilde::System.as_str() {
        Kilde::System
    } else {
        Kilde::Mikrofon
    }
}

/// Keeps the two tracks apart when speakers and corrections are matched by
/// time: people on both can talk at once, and they are never the same speaker.
fn on_timeline(source: Kilde, ms: u64) -> u64 {
    match source {
        Kilde::Mikrofon => ms,
        Kilde::System => ms.saturating_add(1 << 62),
    }
}

/// The segment's time on its own track's timeline.
fn range(segment: &Value) -> (u64, u64) {
    let at = |key: &str| on_timeline(source(segment), segment[key].as_u64().unwrap_or(0));
    (at("startMs"), at("endMs"))
}

fn spans(result: &Value) -> Vec<SpeakerSpan> {
    segments(result)
        .iter()
        .filter(|s| is_numbered(in_room(result), s))
        .filter_map(|s| {
            let (start_ms, slut_ms) = range(s);
            Some(SpeakerSpan {
                start_ms,
                slut_ms,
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
        .chain(previous.corrections.iter().map(|(_, c)| c.nummer))
        .collect();
    let mapping = reconcile_speakers_reserving(&old_spans, &spans(new), &reserved);
    let corrections: Vec<_> = previous
        .corrections
        .iter()
        .map(|&(source, c)| Correction {
            start_ms: on_timeline(source, c.start_ms),
            slut_ms: on_timeline(source, c.slut_ms),
            nummer: c.nummer,
        })
        .collect();
    let in_room = in_room(new);
    let ranges: Vec<_> = segments(new)
        .iter()
        .filter(|s| is_numbered(in_room, s))
        .map(range)
        .collect();
    let mut transferred = transfer_corrections(&corrections, &ranges).into_iter();
    if let Some(list) = new["segments"].as_array_mut() {
        for segment in list.iter_mut().filter(|s| is_numbered(in_room, s)) {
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
