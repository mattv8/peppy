use std::collections::HashMap;
use std::io::Write;

use flate2::{write::GzEncoder, Compression};
use peppy_hosted_api::diagnostics::{
    is_valid_identifier_token, is_valid_report_id, DiagnosticCategory,
};
use serde_json::{json, Value};

pub(crate) fn generate_report_id() -> String {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let uuid = uuid::Uuid::new_v4();
    let suffix: String = uuid
        .as_bytes()
        .iter()
        .take(6)
        .chain(uuid.as_bytes()[9..11].iter())
        .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]))
        .collect();
    format!("PEPPY-{suffix}")
}

pub(crate) enum OtlpBatchKind<'a> {
    Report {
        report_id: &'a str,
        category: DiagnosticCategory,
    },
    Continuous {
        stream_id: &'a str,
    },
}

pub(crate) struct SerializedOtlpBatch {
    pub gzip_bytes: Vec<u8>,
    pub emitted_events: usize,
    pub consumed_lines: usize,
}

fn string_attr(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

fn int_attr(key: &str, value: impl ToString) -> Value {
    json!({"key": key, "value": {"intValue": value.to_string()}})
}

fn event_name(code: u32) -> Option<&'static str> {
    Some(match code {
        24 => "diagnostic_state",
        29 => "live_typing",
        30 => "live_socket",
        31 => "typing_send",
        32 => "typing_inbound",
        33 => "head_typing",
        36 => "database_fault",
        37 => "draft",
        38 => "session_start",
        _ => return None,
    })
}

fn field_name(code: u32) -> Option<&'static str> {
    Some(match code {
        4 => "delay_ms",
        5 => "attempt",
        19 => "count",
        28 => "outcome",
        29 => "reason",
        34 => "dropped",
        35 => "enabled",
        70 => "sqlite_code",
        71 => "site",
        72 => "line",
        73 => "age_ms",
        74 => "draft_stage",
        75 => "wall_clock_ms",
        _ => return None,
    })
}

pub(crate) fn serialize_gzipped_otlp(
    lines: &[String],
    app_version: &str,
    environment: &str,
    kind: OtlpBatchKind<'_>,
    now_epoch_nanos: u128,
) -> Result<SerializedOtlpBatch, String> {
    if !is_valid_identifier_token(app_version)
        || !["production", "development"].contains(&environment)
    {
        return Err("invalid diagnostics resource".into());
    }
    let (ingest_kind, identity) = match kind {
        OtlpBatchKind::Report {
            report_id,
            category,
        } if is_valid_report_id(report_id) => (
            "report",
            vec![
                string_attr("peppy.report_id", report_id),
                string_attr("peppy.category", category.as_str()),
            ],
        ),
        OtlpBatchKind::Continuous { stream_id } if is_valid_identifier_token(stream_id) => (
            "continuous",
            vec![string_attr("peppy.stream_id", stream_id)],
        ),
        _ => return Err("invalid diagnostics identity".into()),
    };
    let mut anchors: HashMap<u64, (u64, i64)> = HashMap::new();
    let mut records = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        if line.len() >= super::recorder::MAX_RECORD_BYTES
            || !super::recorder::is_valid_record(line)
        {
            continue;
        }
        let mut parts = line.split(' ');
        let Some(parsed) = (|| {
            let event = parts.next()?.split_once('=')?.1.parse::<u32>().ok()?;
            let session = parts.next()?.split_once('=')?.1.parse::<u64>().ok()?;
            let timestamp = parts.next()?.split_once('=')?.1.parse::<u64>().ok()?;
            let trace = parts.next()?.split_once('=')?.1.parse::<u64>().ok()?;
            let fields: Option<Vec<(u32, i64)>> = parts
                .map(|part| {
                    let (code, value) = part.split_once('=')?;
                    Some((code.parse().ok()?, value.parse().ok()?))
                })
                .collect();
            Some((event, session, timestamp, trace, fields?))
        })() else {
            continue;
        };
        let (event, session, timestamp, trace, fields) = parsed;
        let Some(name) = event_name(event) else {
            continue;
        };
        if let Some((_, wall)) = fields.iter().find(|(code, _)| event == 38 && *code == 75) {
            anchors.insert(session, (timestamp, *wall));
        }
        let mut attrs = vec![string_attr("peppy.app_version", app_version)];
        attrs.extend(identity.iter().cloned());
        attrs.extend([
            int_attr("peppy.session_token", session),
            int_attr("peppy.client_timestamp_ms", timestamp),
            int_attr("peppy.event_code", event),
            string_attr("peppy.event_name", name),
            int_attr("peppy.trace_seq", trace),
        ]);
        for (code, value) in fields {
            if let Some(name) = field_name(code) {
                attrs.push(int_attr(&format!("peppy.field.{name}"), value));
            }
        }
        if let Some((anchor_ts, wall)) = anchors.get(&session) {
            let estimated = i128::from(*wall) + i128::from(timestamp) - i128::from(*anchor_ts);
            if let Ok(estimated) = i64::try_from(estimated) {
                attrs.push(int_attr("peppy.estimated_wall_clock_ms", estimated));
            }
        }
        records.push((line_index, event == 38, json!({"timeUnixNano": now_epoch_nanos.to_string(), "body": {"stringValue": ""}, "attributes": attrs})));
    }
    let mut payload = json!({"resourceLogs": [{
        "resource": {"attributes": [
            string_attr("service.namespace", "peppy"),
            string_attr("service.name", "peppy-client-diagnostics"),
            string_attr("deployment.environment", environment),
            string_attr("client.platform", "desktop"),
            string_attr("diagnostics.ingest_kind", ingest_kind),
        ]},
        "scopeLogs": [{"scope": {"name": "peppy.diagnostics", "version": "2"}, "logRecords": []}],
    }]});
    let empty_size = serde_json::to_vec(&payload)
        .map_err(|error| error.to_string())?
        .len();
    let mut size = empty_size;
    let mut keep = vec![true; records.len()];
    let mut sizes = Vec::with_capacity(records.len());
    for (_, _, record) in &records {
        let record_size = serde_json::to_vec(record)
            .map_err(|error| error.to_string())?
            .len()
            + 1;
        sizes.push(record_size);
        size += record_size;
    }
    let limit = peppy_hosted_api::diagnostics::MAX_REPORT_BODY_BYTES;
    let mut consumed_lines = lines.len();
    if size.saturating_sub(1) > limit {
        if ingest_kind == "continuous" {
            for index in (0..records.len()).rev() {
                if size.saturating_sub(1) <= limit {
                    break;
                }
                keep[index] = false;
                size -= sizes[index];
                consumed_lines = records[index].0;
            }
            if consumed_lines == 0 {
                return Err("diagnostic record too large".into());
            }
        } else {
            for anchor in [false, true] {
                for index in 0..records.len() {
                    if size.saturating_sub(1) <= limit {
                        break;
                    }
                    if records[index].1 == anchor {
                        keep[index] = false;
                        size -= sizes[index];
                    }
                }
            }
        }
    }
    let selected: Vec<Value> = records
        .into_iter()
        .zip(keep)
        .filter_map(|((_, _, record), keep)| keep.then_some(record))
        .collect();
    let emitted_events = selected.len();
    payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"] = Value::Array(selected);
    let json = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
    if json.len() > limit {
        return Err("diagnostic batch too large".into());
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&json)
        .map_err(|error| error.to_string())?;
    encoder.flush().map_err(|error| error.to_string())?;
    Ok(SerializedOtlpBatch {
        gzip_bytes: encoder.finish().map_err(|error| error.to_string())?,
        emitted_events,
        consumed_lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn report_id_matches_wire_format() {
        for _ in 0..100 {
            assert!(peppy_hosted_api::diagnostics::is_valid_report_id(
                &generate_report_id()
            ));
        }
    }

    #[test]
    fn large_report_and_continuous_batches_are_bounded() {
        let mut lines = vec!["event=38 session=3 timestamp_ms=5 trace=0 75=100".to_owned()];
        lines.extend((0..10_000).map(|_| {
            format!(
                "event=37 session=3 timestamp_ms=8 trace=1 {}",
                "74=9223372036854775807 ".repeat(15).trim_end()
            )
        }));
        for kind in [
            OtlpBatchKind::Report {
                report_id: "PEPPY-23456789",
                category: DiagnosticCategory::Other,
            },
            OtlpBatchKind::Continuous {
                stream_id: "stream",
            },
        ] {
            let batch = serialize_gzipped_otlp(&lines, "1", "production", kind, 123).unwrap();
            let mut json = Vec::new();
            flate2::read::GzDecoder::new(batch.gzip_bytes.as_slice())
                .read_to_end(&mut json)
                .unwrap();
            assert!(json.len() <= peppy_hosted_api::diagnostics::MAX_REPORT_BODY_BYTES);
            assert!(batch.emitted_events < lines.len());
        }
    }

    #[test]
    fn gzip_contains_schema_and_session_anchor() {
        let lines = vec![
            "event=38 session=3 timestamp_ms=5 trace=0 75=100".to_owned(),
            "event=37 session=3 timestamp_ms=8 trace=1 74=2".to_owned(),
            "event=999 session=3 timestamp_ms=9 trace=0".to_owned(),
        ];
        let batch = serialize_gzipped_otlp(
            &lines,
            "1.0",
            "production",
            OtlpBatchKind::Report {
                report_id: "PEPPY-23456789",
                category: peppy_hosted_api::diagnostics::DiagnosticCategory::Other,
            },
            123,
        )
        .unwrap();
        assert_eq!(batch.emitted_events, 2);
        let mut json = String::new();
        flate2::read::GzDecoder::new(batch.gzip_bytes.as_slice())
            .read_to_string(&mut json)
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let resource = &value["resourceLogs"][0];
        assert_eq!(
            resource["resource"]["attributes"].as_array().unwrap().len(),
            5
        );
        let records = resource["scopeLogs"][0]["logRecords"].as_array().unwrap();
        assert_eq!(records[1]["timeUnixNano"], "123");
        assert_eq!(records[1]["body"]["stringValue"], "");
        assert!(records[1]["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["key"] == "peppy.estimated_wall_clock_ms"
                && item["value"]["intValue"] == "103"));
    }

    #[test]
    fn rejects_invalid_identity_and_environment() {
        for (version, environment, stream) in [
            ("bad version", "production", "stream"),
            ("1", "staging", "stream"),
            ("1", "development", "bad stream"),
        ] {
            assert!(serialize_gzipped_otlp(
                &[],
                version,
                environment,
                OtlpBatchKind::Continuous { stream_id: stream },
                0,
            )
            .is_err());
        }
        assert!(serialize_gzipped_otlp(
            &[],
            "1",
            "production",
            OtlpBatchKind::Report {
                report_id: "invalid",
                category: peppy_hosted_api::diagnostics::DiagnosticCategory::Other,
            },
            0,
        )
        .is_err());
    }
}
