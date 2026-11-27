//! Minimal RECORD CSV helper (no per-file cryptographic re-hashing on unpack).
use eyre::{Result, ensure, eyre};

use super::usage::InspectionUsage;
use super::WheelLimits;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CsvState {
    Start,
    Unquoted,
    Quoted,
    AfterQuote,
}

fn field_end(field: &mut Vec<u8>, row: &mut Vec<String>) -> Result<()> {
    row.push(
        String::from_utf8(std::mem::take(field)).map_err(|_| eyre!("RECORD CSV invalid UTF-8"))?,
    );
    Ok(())
}

pub(super) fn parse_csv(
    bytes: &[u8],
    _limits: WheelLimits,
    usage: &mut InspectionUsage,
) -> Result<Vec<[String; 3]>> {
    let mut state = CsvState::Start;
    let mut field = Vec::new();
    let mut row = Vec::new();
    let mut rows = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        let newline = matches!(
            state,
            CsvState::Start | CsvState::Unquoted | CsvState::AfterQuote
        ) && matches!(byte, b'\r' | b'\n');
        if newline || (state != CsvState::Quoted && byte == b',') {
            if byte == b'\r' && bytes.get(at + 1) == Some(&b'\n') {
                at += 1;
            }
            field_end(&mut field, &mut row)?;
            state = CsvState::Start;
            if newline {
                while row.len() < 3 {
                    row.push(String::new());
                }
                if row.len() == 3 {
                    rows.push(std::mem::take(&mut row).try_into().unwrap());
                } else {
                    row.clear();
                }
            }
            at += 1;
            continue;
        }
        let append = match state {
            CsvState::Start if byte == b'"' => {
                state = CsvState::Quoted;
                false
            }
            CsvState::Start => {
                state = CsvState::Unquoted;
                true
            }
            CsvState::Unquoted => true,
            CsvState::Quoted if byte == b'"' => {
                state = CsvState::AfterQuote;
                false
            }
            CsvState::Quoted => true,
            CsvState::AfterQuote if byte == b'"' => {
                state = CsvState::Quoted;
                true
            }
            CsvState::AfterQuote => false,
        };
        if append {
            field.push(byte);
        }
        at += 1;
    }
    ensure!(
        state != CsvState::Quoted,
        "RECORD CSV unterminated quoted field"
    );
    if !field.is_empty() || !row.is_empty() {
        field_end(&mut field, &mut row)?;
        while row.len() < 3 {
            row.push(String::new());
        }
        if row.len() == 3 {
            rows.push(row.try_into().unwrap());
        }
    }
    usage.record_rows = usage.record_rows.max(rows.len());
    Ok(rows)
}
