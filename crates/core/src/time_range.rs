use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::{Error, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeRange {
    pub start: String,
    pub stop: String,
}

pub(crate) fn parse_bounds(start: &str, stop: &str) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    fn parse(text: &str) -> Result<DateTime<Utc>> {
        let time = DateTime::parse_from_rfc3339(text.trim())
            .map_err(|_| Error::Invalid("起止时间须使用带时区的 RFC 3339 格式".into()))?
            .with_timezone(&Utc);
        if time.timestamp_subsec_nanos() >= 1_000_000_000 {
            return Err(Error::Invalid("起止时间须为有效的纳秒时间戳".into()));
        }
        Ok(time)
    }
    let start = parse(start)?;
    let stop = parse(stop)?;
    if start >= stop {
        return Err(Error::Invalid("开始时间须早于结束时间".into()));
    }
    Ok((start, stop))
}

pub(crate) fn integer_bounds(
    start: DateTime<Utc>,
    stop: DateTime<Utc>,
    precision: &str,
) -> Result<(i64, i64)> {
    let nanos_per_unit = match precision {
        "s" => 1_000_000_000,
        "ms" => 1_000_000,
        "us" => 1_000,
        "ns" => 1,
        _ => return Err(Error::Invalid("无法识别服务端的时间精度".into())),
    };
    let ceil = |time: DateTime<Utc>| {
        // 两个边界都向上取整，以保留整数时间戳上的半开区间。
        let nanos = i128::from(time.timestamp()) * 1_000_000_000
            + i128::from(time.timestamp_subsec_nanos());
        let units =
            nanos.div_euclid(nanos_per_unit) + i128::from(nanos.rem_euclid(nanos_per_unit) != 0);
        i64::try_from(units).map_err(|_| Error::Invalid("起止时间超出服务端时间戳范围".into()))
    };
    Ok((ceil(start)?, ceil(stop)?))
}
