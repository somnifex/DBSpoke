use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::types::Type;
use crate::{Dameng, DmTypeInfo, DmValueRef};
use sqlx_core::error::BoxDynError;

impl Type<Dameng> for NaiveDate {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::date()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 10 | 12 | 22 | 24)
    }
}

impl Encode<'_, Dameng> for NaiveDate {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&encode_date(*self));
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for NaiveDate {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if let Some(date) = decode_date(bytes) {
            return Ok(date);
        }
        let text = std::str::from_utf8(bytes)?;
        Ok(NaiveDate::parse_from_str(
            &text[..10.min(text.len())],
            "%Y-%m-%d",
        )?)
    }
}

impl Type<Dameng> for NaiveTime {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::time()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 11 | 25)
    }
}

impl Encode<'_, Dameng> for NaiveTime {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&encode_time(*self));
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for NaiveTime {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if let Some(time) = decode_time(bytes) {
            return Ok(time);
        }
        let text = std::str::from_utf8(bytes)?;
        Ok(NaiveTime::parse_from_str(text, "%H:%M:%S")
            .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M:%S%.f"))?)
    }
}

impl Type<Dameng> for NaiveDateTime {
    fn type_info() -> DmTypeInfo {
        DmTypeInfo::timestamp()
    }

    fn compatible(ty: &DmTypeInfo) -> bool {
        matches!(ty.type_code, 10 | 12 | 22 | 24)
    }
}

impl Encode<'_, Dameng> for NaiveDateTime {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&encode_timestamp(*self));
        Ok(IsNull::No)
    }
}

impl Decode<'_, Dameng> for NaiveDateTime {
    fn decode(value: DmValueRef<'_>) -> Result<Self, BoxDynError> {
        let bytes = value.as_bytes()?;
        if let Some(timestamp) = decode_timestamp(bytes) {
            return Ok(timestamp);
        }
        let text = std::str::from_utf8(bytes)?;
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f"))
            .map_err(Into::into)
    }
}

fn encode_date(date: NaiveDate) -> [u8; 3] {
    let year = date.year();
    let month = date.month() as u8;
    let day = date.day() as u8;
    [
        (year & 0xff) as u8,
        (((year >> 8) as u8) & 0x7f) | ((month & 0x01) << 7),
        ((month & 0x0e) >> 1) | (day << 3),
    ]
}

fn encode_time(time: NaiveTime) -> [u8; 5] {
    let hour = time.hour() as u8;
    let minute = time.minute() as u8;
    let second = time.second() as u8;
    let millisecond = (time.nanosecond() / 1_000_000) as u16;
    [
        hour | ((minute & 0x07) << 5),
        ((minute & 0x38) >> 3) | ((second & 0x1f) << 3),
        ((second & 0x20) >> 5) | ((millisecond as u8 & 0x7f) << 1),
        ((millisecond >> 7) & 0xff) as u8,
        ((millisecond >> 15) & 0xff) as u8,
    ]
}

fn encode_timestamp(timestamp: NaiveDateTime) -> [u8; 8] {
    let date = encode_date(timestamp.date());
    let time = encode_time(timestamp.time());
    [
        date[0], date[1], date[2], time[0], time[1], time[2], time[3], time[4],
    ]
}

fn decode_date(bytes: &[u8]) -> Option<NaiveDate> {
    match bytes.len() {
        3 => {
            let year = i16::from_le_bytes([bytes[0], bytes[1]]) & 0x7fff;
            let month = ((bytes[1] as u16 >> 7) & 1) + ((bytes[2] as u16 & 0x07) << 1);
            let day = (bytes[2] as u16 >> 3) & 0x1f;
            NaiveDate::from_ymd_opt(year as i32, month as u32, day as u32)
        }
        len if len >= 7 => {
            let year = u16::from_be_bytes([bytes[0], bytes[1]]) as i32;
            NaiveDate::from_ymd_opt(year, bytes[2] as u32, bytes[3] as u32)
        }
        _ => None,
    }
}

fn decode_time(bytes: &[u8]) -> Option<NaiveTime> {
    if bytes.len() < 5 {
        return None;
    }
    let hour = bytes[0] & 0x1f;
    let minute = ((bytes[0] >> 5) & 0x07) | ((bytes[1] & 0x07) << 3);
    let second = ((bytes[1] >> 3) & 0x1f) | ((bytes[2] & 0x01) << 5);
    let millisecond =
        ((bytes[2] as u32 >> 1) & 0x7f) | ((bytes[3] as u32) << 7) | ((bytes[4] as u32) << 15);
    NaiveTime::from_hms_milli_opt(hour as u32, minute as u32, second as u32, millisecond)
}

fn decode_timestamp(bytes: &[u8]) -> Option<NaiveDateTime> {
    match bytes.len() {
        8 => {
            let date = decode_date(&bytes[..3])?;
            let time = decode_time(&bytes[3..])?;
            Some(NaiveDateTime::new(date, time))
        }
        11 => {
            let year = u16::from_be_bytes([bytes[0], bytes[1]]) as i32;
            let date = NaiveDate::from_ymd_opt(year, bytes[2] as u32, bytes[3] as u32)?;
            let nanos = u32::from_be_bytes([bytes[7], bytes[8], bytes[9], bytes[10]]);
            date.and_hms_nano_opt(bytes[4] as u32, bytes[5] as u32, bytes[6] as u32, nanos)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_date_time_roundtrip() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        assert_eq!(decode_date(&encode_date(date)), Some(date));

        let time = NaiveTime::from_hms_milli_opt(12, 34, 56, 789).unwrap();
        assert_eq!(decode_time(&encode_time(time)), Some(time));

        let timestamp = NaiveDateTime::new(date, time);
        assert_eq!(
            decode_timestamp(&encode_timestamp(timestamp)),
            Some(timestamp)
        );
    }
}
