//! Bounded session timeline, cursors and wait matching (KTD3, KTD4, R3–R5).
//!
//! Rust owns the long-lived copy of captured evidence: each entry has a
//! source sequence from the target (when present), a Rust receive sequence and
//! a source clock. Pages are bound to one session, one filter signature and
//! one query upper bound; appending new events never moves an earlier page
//! bound. Evicting entries invalidates cursors that would skip lost data and
//! reports the available range.

use blake3::Hasher;
use serde_json::{Map, Value, json};

use super::bound_records;
use super::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, now_rfc3339};

/// Maximum entries retained in one Rust session timeline.
pub const MAX_TIMELINE_EVENTS: usize = 2000;
/// Maximum encoded bytes retained in one Rust session timeline.
pub const MAX_TIMELINE_BYTES: usize = 4 * 1024 * 1024;
/// Default wait duration for a marker, error or hit.
pub const DEFAULT_WAIT_MS: u64 = 30_000;
/// Maximum wait duration.
pub const MAX_WAIT_MS: u64 = 120_000;
/// Maximum read-only window after a normal stop or natural capture end.
#[allow(dead_code)]
pub const READ_GRACE_MS: u64 = 60_000;
/// Maximum bytes for the summary object in a response.
pub const MAX_SUMMARY_BYTES: usize = 4 * 1024;

#[derive(Debug)]
pub enum TimelineError {
    InvalidParams(String),
    CursorSessionMismatch,
    CursorFilterMismatch,
    Evicted {
        available_from: u64,
        available_to: u64,
        evicted_through: u64,
    },
    AroundEventMissing(u64),
    PageTooLarge,
}

impl TimelineError {
    pub fn code(&self) -> &'static str {
        match self {
            TimelineError::InvalidParams(_) => "invalid_params",
            TimelineError::CursorSessionMismatch => "cursor_session_mismatch",
            TimelineError::CursorFilterMismatch => "cursor_filter_mismatch",
            TimelineError::Evicted { .. } => "evicted",
            TimelineError::AroundEventMissing(_) => "around_event_missing",
            TimelineError::PageTooLarge => "page_too_large",
        }
    }

    pub fn message(&self) -> String {
        match self {
            TimelineError::InvalidParams(message) => message.clone(),
            TimelineError::CursorSessionMismatch => {
                "cursor belongs to a different capture session".to_string()
            }
            TimelineError::CursorFilterMismatch => {
                "cursor was issued for a different read filter".to_string()
            }
            TimelineError::Evicted {
                available_from,
                available_to,
                evicted_through,
            } => format!(
                "requested events were evicted; available range is {available_from}..={available_to} (evicted through {evicted_through})"
            ),
            TimelineError::AroundEventMissing(seq) => {
                format!("no event with receive_seq {seq} is available")
            }
            TimelineError::PageTooLarge => {
                "one event exceeds the response budget and could not be shortened".to_string()
            }
        }
    }

    pub fn data(&self) -> Value {
        match self {
            TimelineError::Evicted {
                available_from,
                available_to,
                evicted_through,
            } => json!({
                "available_from": available_from,
                "available_to": available_to,
                "evicted_through": evicted_through,
            }),
            TimelineError::AroundEventMissing(seq) => json!({ "around_event": seq }),
            _ => json!({}),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadFilter {
    pub types: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
}

impl ReadFilter {
    pub fn parse(value: &Option<Value>) -> Result<Self, TimelineError> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(object) = value.as_object() else {
            return Err(TimelineError::InvalidParams(
                "read filters must be a JSON object".to_string(),
            ));
        };
        for key in object.keys() {
            if key != "types" && key != "events" {
                return Err(TimelineError::InvalidParams(format!(
                    "unknown read filter '{key}'; use types and/or events"
                )));
            }
        }
        let list = |key: &str| -> Result<Option<Vec<String>>, TimelineError> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Array(items)) => {
                    let mut out = Vec::new();
                    for item in items {
                        let Some(text) = item.as_str() else {
                            return Err(TimelineError::InvalidParams(format!(
                                "read filter '{key}' must contain strings"
                            )));
                        };
                        if text.is_empty() {
                            return Err(TimelineError::InvalidParams(format!(
                                "read filter '{key}' must not contain empty strings"
                            )));
                        }
                        out.push(text.to_string());
                    }
                    out.sort();
                    out.dedup();
                    Ok(if out.is_empty() { None } else { Some(out) })
                }
                Some(_) => Err(TimelineError::InvalidParams(format!(
                    "read filter '{key}' must be an array of strings"
                ))),
            }
        };
        Ok(Self {
            types: list("types")?,
            events: list("events")?,
        })
    }

    pub fn canonical(&self) -> String {
        let mut parts = Vec::new();
        if let Some(types) = &self.types {
            parts.push(format!("types={}", types.join(",")));
        }
        if let Some(events) = &self.events {
            parts.push(format!("events={}", events.join(",")));
        }
        parts.join(";")
    }

    pub fn signature_hash(&self) -> String {
        let mut hasher = Hasher::new();
        hasher.update(self.canonical().as_bytes());
        hasher.finalize().to_hex()[..10].to_string()
    }

    pub fn matches(&self, entry: &Value) -> bool {
        if let Some(types) = &self.types {
            let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
            if !types.iter().any(|item| item == kind) {
                return false;
            }
        }
        if let Some(events) = &self.events {
            let name = entry.get("event").and_then(Value::as_str).unwrap_or("");
            if !events.iter().any(|item| item == name) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct ReadPage {
    pub records: Vec<Value>,
    pub next_cursor: Option<String>,
    pub around_event: Option<u64>,
    pub upper_seq: u64,
    pub total_matching: usize,
    pub truncated_record: bool,
    pub filter_signature: String,
}

pub struct Timeline {
    entries: Vec<Value>,
    bytes: usize,
    receive_seq: u64,
    evicted_total: u64,
    evicted_from_seq: Option<u64>,
    evicted_to_seq: Option<u64>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
            receive_seq: 0,
            evicted_total: 0,
            evicted_from_seq: None,
            evicted_to_seq: None,
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.receive_seq
    }

    pub fn entries(&self) -> &[Value] {
        &self.entries
    }

    #[allow(dead_code)]
    pub fn present(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.evicted_total = 0;
        self.evicted_from_seq = None;
        self.evicted_to_seq = None;
    }

    fn truncate_entry(entry: &mut Value) -> bool {
        let mut truncated = false;
        if let Value::Object(map) = entry {
            for value in map.values_mut() {
                if let Value::String(text) = value
                    && text.len() > 4096
                {
                    *text = format!("{}…[truncated {} bytes]", &text[..4096], text.len() - 4096);
                    truncated = true;
                }
            }
            if truncated {
                map.insert("truncated".to_string(), json!(true));
            }
        }
        truncated
    }

    fn drop_oldest(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let oldest = self.entries.remove(0);
        let size = serde_json::to_vec(&oldest)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        self.bytes = self.bytes.saturating_sub(size);
        self.evicted_total += 1;
        if let Some(seq) = oldest.get("receive_seq").and_then(Value::as_u64) {
            self.evicted_from_seq = Some(
                self.evicted_from_seq
                    .map_or(seq, |current| current.min(seq)),
            );
            self.evicted_to_seq = Some(self.evicted_to_seq.map_or(seq, |current| current.max(seq)));
        }
        true
    }

    /// Append an entry with a fresh Rust receive sequence, enforcing both
    /// capacities by evicting the oldest entries first.
    pub fn push(&mut self, mut entry: Value) -> Value {
        self.receive_seq += 1;
        let seq = self.receive_seq;
        if let Value::Object(map) = &mut entry {
            map.insert("receive_seq".to_string(), json!(seq));
        }
        let mut size = serde_json::to_vec(&entry)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        if size > MAX_TIMELINE_BYTES {
            Self::truncate_entry(&mut entry);
            size = serde_json::to_vec(&entry)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
            if let Value::Object(map) = &mut entry {
                map.insert("truncated".to_string(), json!(true));
            }
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_TIMELINE_EVENTS || self.bytes + size > MAX_TIMELINE_BYTES)
        {
            if !self.drop_oldest() {
                break;
            }
        }
        if self.bytes + size > MAX_TIMELINE_BYTES {
            // A single oversized entry still did not fit after shortening;
            // keep a minimal marker instead of breaking the bound.
            entry = json!({
                "receive_seq": seq,
                "type": "truncated",
                "source": "server",
                "bytes": size,
                "truncated": true,
            });
            size = serde_json::to_vec(&entry)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
        }
        self.entries.push(entry.clone());
        self.bytes += size;
        entry
    }

    pub fn available_range(&self) -> (u64, u64) {
        match (
            self.entries
                .first()
                .and_then(|entry| entry.get("receive_seq").and_then(Value::as_u64)),
            self.entries
                .last()
                .and_then(|entry| entry.get("receive_seq").and_then(Value::as_u64)),
        ) {
            (Some(first), Some(last)) => (first, last),
            _ => (self.receive_seq.saturating_add(1), self.receive_seq),
        }
    }

    pub fn evicted_info(&self) -> Value {
        json!({
            "total": self.evicted_total,
            "from_seq": self.evicted_from_seq,
            "to_seq": self.evicted_to_seq,
        })
    }

    pub fn summary(&self) -> Value {
        let mut by_type = Map::new();
        let mut by_event = Map::new();
        for entry in &self.entries {
            let kind = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let count = by_type.entry(kind.to_string()).or_insert_with(|| json!(0));
            if let Some(number) = count.as_u64() {
                *count = json!(number + 1);
            }
            if kind == "event"
                && let Some(name) = entry.get("event").and_then(Value::as_str)
            {
                let count = by_event.entry(name.to_string()).or_insert_with(|| json!(0));
                if let Some(number) = count.as_u64() {
                    *count = json!(number + 1);
                }
            }
        }
        let (first, last) = self.available_range();
        json!({
            "count": self.entries.len(),
            "bytes": self.bytes,
            "receive_seq": self.receive_seq,
            "first_receive_seq": (self.entries.is_empty()).then_some(Value::Null).unwrap_or(json!(first)),
            "last_receive_seq": (self.entries.is_empty()).then_some(Value::Null).unwrap_or(json!(last)),
            "by_type": by_type,
            "by_event": by_event,
            "evicted": self.evicted_info(),
            "limits": {
                "max_events": MAX_TIMELINE_EVENTS,
                "max_bytes": MAX_TIMELINE_BYTES,
                "max_page_records": MAX_READ_LIMIT,
                "default_page_records": DEFAULT_READ_LIMIT,
                "max_summary_bytes": MAX_SUMMARY_BYTES,
            },
        })
    }

    fn evicted_error(&self) -> TimelineError {
        let (available_from, available_to) = self.available_range();
        TimelineError::Evicted {
            available_from,
            available_to,
            evicted_through: self.evicted_to_seq.unwrap_or(0),
        }
    }

    fn cursor_token(session_id: &str, upper_seq: u64, after_seq: u64, filter_hash: &str) -> String {
        format!("v1:{session_id}:{upper_seq}:{after_seq}:{filter_hash}")
    }

    fn parse_cursor(token: &str) -> Result<(String, u64, u64, String), TimelineError> {
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() != 5 || parts[0] != "v1" {
            return Err(TimelineError::InvalidParams(
                "invalid cursor token".to_string(),
            ));
        }
        let upper = parts[2].parse::<u64>().map_err(|_| {
            TimelineError::InvalidParams("cursor upper bound is not valid".to_string())
        })?;
        let after = parts[3].parse::<u64>().map_err(|_| {
            TimelineError::InvalidParams("cursor position is not valid".to_string())
        })?;
        Ok((parts[1].to_string(), upper, after, parts[4].to_string()))
    }

    pub fn read(
        &self,
        session_id: &str,
        cursor: Option<&str>,
        around_event: Option<u64>,
        limit: Option<usize>,
        filter: &ReadFilter,
    ) -> Result<ReadPage, TimelineError> {
        if cursor.is_some() && around_event.is_some() {
            return Err(TimelineError::InvalidParams(
                "cursor and around_event are mutually exclusive".to_string(),
            ));
        }
        let limit = limit
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_READ_LIMIT.max(1).min(MAX_PAGE_SIZE));
        let filter_hash = filter.signature_hash();
        if let Some(around) = around_event {
            let index = self
                .entries
                .iter()
                .position(|entry| entry.get("receive_seq").and_then(Value::as_u64) == Some(around));
            let index = match index {
                Some(index) => index,
                None => {
                    if self.evicted_to_seq.is_some_and(|to| around <= to)
                        && self.evicted_from_seq.is_some_and(|from| around >= from)
                    {
                        return Err(self.evicted_error());
                    }
                    return Err(TimelineError::AroundEventMissing(around));
                }
            };
            if !filter.matches(&self.entries[index]) {
                return Err(TimelineError::AroundEventMissing(around));
            }
            let half = limit / 2;
            let mut start = index.saturating_sub(half);
            let mut end = (start + limit).min(self.entries.len());
            if end - start < limit {
                start = end.saturating_sub(limit);
            }
            if end < start + limit {
                end = (start + limit).min(self.entries.len());
            }
            let window: Vec<Value> = self.entries[start..end]
                .iter()
                .filter(|entry| filter.matches(entry))
                .cloned()
                .collect();
            let total_matching = window.len();
            let page = bound_records(&window, 0, limit);
            if page.records.is_empty() && !window.is_empty() {
                return Err(TimelineError::PageTooLarge);
            }
            return Ok(ReadPage {
                records: page.records,
                next_cursor: None,
                around_event: Some(around),
                upper_seq: self.receive_seq,
                total_matching,
                truncated_record: page.truncated_record,
                filter_signature: filter.canonical(),
            });
        }
        let (upper_seq, after_seq, first_page) = match cursor {
            Some(token) => {
                let (cursor_session, upper, after, hash) = Self::parse_cursor(token)?;
                if cursor_session != session_id {
                    return Err(TimelineError::CursorSessionMismatch);
                }
                if hash != filter_hash {
                    return Err(TimelineError::CursorFilterMismatch);
                }
                (upper.min(self.receive_seq), after, false)
            }
            None => (self.receive_seq, 0, true),
        };
        if !first_page
            && let Some(evicted_to) = self.evicted_to_seq
            && after_seq < evicted_to
        {
            return Err(self.evicted_error());
        }
        let matching: Vec<Value> = self
            .entries
            .iter()
            .filter(|entry| {
                let seq = entry
                    .get("receive_seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                seq > after_seq && seq <= upper_seq && filter.matches(entry)
            })
            .cloned()
            .collect();
        let total_matching = matching.len();
        let page = bound_records(&matching, 0, limit);
        if page.records.is_empty() && !matching.is_empty() {
            return Err(TimelineError::PageTooLarge);
        }
        let consumed = if page.truncated_record {
            page.next_cursor.unwrap_or(page.records.len().max(1))
        } else {
            page.records.len()
        };
        let has_more = consumed > 0 && consumed < matching.len();
        let next_cursor = if has_more {
            let last_seq = page
                .records
                .last()
                .and_then(|entry| entry.get("receive_seq").and_then(Value::as_u64))
                .or_else(|| {
                    matching
                        .get(consumed.saturating_sub(1))
                        .and_then(|entry| entry.get("receive_seq").and_then(Value::as_u64))
                })
                .unwrap_or(upper_seq);
            Some(Self::cursor_token(
                session_id,
                upper_seq,
                last_seq,
                &filter_hash,
            ))
        } else {
            None
        };
        Ok(ReadPage {
            records: page.records,
            next_cursor,
            around_event: None,
            upper_seq,
            total_matching,
            truncated_record: page.truncated_record,
            filter_signature: filter.canonical(),
        })
    }

    pub fn next_match(&self, after_seq: u64, until: &[String]) -> Option<Value> {
        for entry in &self.entries {
            let seq = entry
                .get("receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if seq <= after_seq {
                continue;
            }
            let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let matched = until.iter().any(|rule| match rule.as_str() {
                "any" => true,
                "marker" => kind == "marker",
                "error" => kind == "error",
                "hit" => kind == "hit",
                "event" => kind == "event",
                "key" => kind == "key",
                "coverage_gap" => kind == "coverage_gap",
                _ => false,
            });
            if matched {
                return Some(entry.clone());
            }
        }
        None
    }
}

pub const DEFAULT_READ_LIMIT: usize = 50;
pub const MAX_READ_LIMIT: usize = 100;

/// Read-only deadline after a stop: the smaller of the remaining
/// authorization lifetime and the fixed grace window.
#[allow(dead_code)]
pub fn read_deadline_ms(stop_at_ms: u64, authorization_deadline_ms: u64) -> u64 {
    stop_at_ms
        .saturating_add(READ_GRACE_MS)
        .min(authorization_deadline_ms)
}

#[allow(dead_code)]
pub fn read_allowed(now_ms: u64, read_deadline_ms: u64) -> bool {
    now_ms <= read_deadline_ms
}

/// Wait rules accepted by `debug_session wait`.
pub fn normalize_wait_until(until: Option<&[String]>) -> Result<Vec<String>, TimelineError> {
    let rules = match until {
        None => vec!["marker".to_string(), "error".to_string()],
        Some(items) if items.is_empty() => {
            return Err(TimelineError::InvalidParams(
                "until must name at least one of marker, error, hit or any".to_string(),
            ));
        }
        Some(items) => items.to_vec(),
    };
    for rule in &rules {
        if !matches!(
            rule.as_str(),
            "any" | "marker" | "error" | "hit" | "event" | "key" | "coverage_gap"
        ) {
            return Err(TimelineError::InvalidParams(format!(
                "unknown wait rule '{rule}'; use marker, error, hit or any"
            )));
        }
    }
    Ok(rules)
}

/// Build a compact summary value for a wait/read response.
pub fn compact_summary(summary: Value) -> Value {
    let encoded = serde_json::to_vec(&summary).unwrap_or_default();
    if encoded.len() <= MAX_SUMMARY_BYTES {
        return summary;
    }
    json!({
        "truncated": true,
        "bytes": encoded.len(),
        "collected_at": now_rfc3339(),
        "note": "timeline summary exceeded the 4 KiB summary budget",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, kind: &str) -> Value {
        json!({
            "source_seq": seq,
            "source_clock_ms": 1000 + seq,
            "type": kind,
            "event": if kind == "event" { json!("WinClosed") } else { Value::Null },
        })
    }

    #[test]
    fn timeline_assigns_receive_sequence_and_caps_count() {
        let mut timeline = Timeline::new();
        for index in 1..=2005 {
            timeline.push(event(index, "event"));
        }
        assert_eq!(timeline.present(), MAX_TIMELINE_EVENTS);
        assert_eq!(timeline.next_seq(), 2005);
        let summary = timeline.summary();
        assert_eq!(summary["count"], json!(MAX_TIMELINE_EVENTS));
        assert_eq!(summary["first_receive_seq"], json!(6));
        assert_eq!(summary["last_receive_seq"], json!(2005));
        assert_eq!(summary["evicted"]["total"], json!(5));
        assert_eq!(summary["evicted"]["to_seq"], json!(5));
        assert!(timeline.bytes() <= MAX_TIMELINE_BYTES);
    }

    #[test]
    fn timeline_truncates_oversized_entry_and_caps_bytes() {
        let mut timeline = Timeline::new();
        let huge = "x".repeat(5 * 1024 * 1024);
        let stored = timeline.push(json!({"type": "error", "message": huge}));
        assert_eq!(stored["truncated"], json!(true));
        assert!(stored["message"].as_str().unwrap().len() <= 8192);
        assert_eq!(timeline.present(), 1);
        assert!(timeline.bytes() <= MAX_TIMELINE_BYTES);

        let mut second = Timeline::new();
        let big = "y".repeat(3 * 1024 * 1024);
        second.push(json!({"type": "error", "message": big.clone()}));
        second.push(json!({"type": "error", "message": big}));
        assert_eq!(second.present(), 1);
        assert_eq!(second.evicted_info()["total"], json!(1));
        assert!(second.bytes() <= MAX_TIMELINE_BYTES);
    }

    #[test]
    fn cursor_keeps_old_upper_bound_and_rejects_filter_or_session_changes() {
        let mut timeline = Timeline::new();
        for index in 1..=3 {
            timeline.push(event(index, "event"));
        }
        let filter = ReadFilter::parse(&Some(json!({"types": ["event"]}))).unwrap();
        let page1 = timeline
            .read("rec-1", None, None, Some(1), &filter)
            .unwrap();
        assert_eq!(page1.records.len(), 1);
        assert_eq!(page1.records[0]["receive_seq"], json!(1));
        let cursor = page1.next_cursor.clone().unwrap();
        assert_eq!(page1.upper_seq, 3);
        // Appending after the first page must not move the old upper bound.
        timeline.push(event(4, "event"));
        let page2 = timeline
            .read("rec-1", Some(&cursor), None, Some(1), &filter)
            .unwrap();
        assert_eq!(page2.records[0]["receive_seq"], json!(2));
        assert_eq!(page2.upper_seq, 3);
        let mismatch = timeline.read("rec-2", Some(&cursor), None, Some(1), &filter);
        assert!(matches!(
            mismatch,
            Err(TimelineError::CursorSessionMismatch)
        ));
        let other = ReadFilter::parse(&Some(json!({"types": ["marker"]}))).unwrap();
        let mismatch = timeline.read("rec-1", Some(&cursor), None, Some(1), &other);
        assert!(matches!(mismatch, Err(TimelineError::CursorFilterMismatch)));
    }

    #[test]
    fn evicted_cursor_reports_available_range() {
        let mut timeline = Timeline::new();
        for index in 1..=3 {
            timeline.push(event(index, "event"));
        }
        let filter = ReadFilter::default();
        let page1 = timeline
            .read("rec-1", None, None, Some(1), &filter)
            .unwrap();
        let cursor = page1.next_cursor.unwrap();
        for index in 4..=2010 {
            timeline.push(event(index, "event"));
        }
        let error = timeline
            .read("rec-1", Some(&cursor), None, Some(1), &filter)
            .unwrap_err();
        match error {
            TimelineError::Evicted {
                available_from,
                available_to,
                evicted_through,
            } => {
                assert_eq!(available_from, 11);
                assert_eq!(available_to, 2010);
                assert_eq!(evicted_through, 10);
            }
            other => panic!("expected evicted, got {other:?}"),
        }
    }

    #[test]
    fn around_event_returns_bounded_context_and_reports_missing() {
        let mut timeline = Timeline::new();
        for index in 1..=10 {
            timeline.push(event(index, if index % 2 == 0 { "error" } else { "event" }));
        }
        let filter = ReadFilter::default();
        let page = timeline
            .read("rec-1", None, Some(5), Some(3), &filter)
            .unwrap();
        assert_eq!(page.around_event, Some(5));
        let seqs: Vec<u64> = page
            .records
            .iter()
            .map(|record| record["receive_seq"].as_u64().unwrap())
            .collect();
        assert!(seqs.contains(&5), "{seqs:?}");
        assert_eq!(seqs.len(), 3);
        let missing = timeline.read("rec-1", None, Some(99), Some(3), &filter);
        assert!(matches!(
            missing,
            Err(TimelineError::AroundEventMissing(99))
        ));
        let conflict = timeline.read("rec-1", Some("bad"), Some(5), Some(3), &filter);
        assert!(matches!(conflict, Err(TimelineError::InvalidParams(_))));
    }

    #[test]
    fn wait_matching_and_rules_follow_receive_order() {
        let mut timeline = Timeline::new();
        timeline.push(json!({"type": "marker", "origin": "local"}));
        timeline.push(json!({"type": "error", "message": "boom"}));
        timeline.push(json!({"type": "hit", "hit_id": "hit-1"}));
        let marker_or_error = normalize_wait_until(None).unwrap();
        let first = timeline.next_match(0, &marker_or_error).unwrap();
        assert_eq!(first["receive_seq"], json!(1));
        assert_eq!(first["type"], json!("marker"));
        let second = timeline.next_match(1, &marker_or_error).unwrap();
        assert_eq!(second["receive_seq"], json!(2));
        assert_eq!(second["type"], json!("error"));
        assert!(timeline.next_match(2, &marker_or_error).is_none());
        let hit = timeline
            .next_match(
                0,
                &normalize_wait_until(Some(&["hit".to_string()])).unwrap(),
            )
            .unwrap();
        assert_eq!(hit["receive_seq"], json!(3));
        assert!(normalize_wait_until(Some(&["bogus".to_string()])).is_err());
    }

    #[test]
    fn controlled_clock_read_deadline_takes_smaller_of_grace_and_authorization() {
        // Stop at t=1_000ms, authorization lasts to t=100_000ms: grace wins.
        assert_eq!(read_deadline_ms(1_000, 100_000), 61_000);
        // Authorization ends sooner than the grace window: authorization wins.
        assert_eq!(read_deadline_ms(1_000, 5_000), 5_000);
        assert!(read_allowed(61_000, 61_000));
        assert!(!read_allowed(61_001, 61_000));
        assert!(!read_allowed(5_001, 5_000));
    }
}
