//! Type encode/decode implementations.

mod bool;
mod bytes;
mod float;
mod geometry;
mod int;
mod str;

#[cfg(feature = "chrono")]
mod chrono;

#[cfg(feature = "rust_decimal")]
mod decimal;

pub use geometry::DmGeometry;
pub(crate) use sqlx_core::types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Decode;
    use crate::encode::{Encode, IsNull};
    use crate::{Dameng, DmTypeInfo, DmValueRef};

    fn roundtrip_int(v: i32) {
        let mut buf = Vec::new();
        assert!(matches!(
            Encode::<Dameng>::encode_by_ref(&v, &mut buf).unwrap(),
            IsNull::No
        ));
        let decoded: i32 = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::int(),
        })
        .unwrap();
        assert_eq!(decoded, v);
    }

    #[test]
    fn int_roundtrip() {
        roundtrip_int(0);
        roundtrip_int(-1);
        roundtrip_int(1_000_000);
    }

    #[test]
    fn bool_roundtrip() {
        for v in [false, true] {
            let mut buf = Vec::new();
            let _ = Encode::<Dameng>::encode_by_ref(&v, &mut buf).unwrap();
            let decoded: bool = Decode::<Dameng>::decode(DmValueRef {
                value: Some(&buf),
                type_info: DmTypeInfo::bit(),
            })
            .unwrap();
            assert_eq!(decoded, v);
        }
    }

    #[test]
    fn str_and_bytes_roundtrip() {
        let mut buf = Vec::new();
        let _ = Encode::<Dameng>::encode_by_ref(&"你好", &mut buf).unwrap();
        let s: String = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::varchar(),
        })
        .unwrap();
        assert_eq!(s, "你好");

        let mut buf = Vec::new();
        let bytes = vec![0_u8, 255, 7];
        let _ = Encode::<Dameng>::encode_by_ref(&bytes, &mut buf).unwrap();
        let out: Vec<u8> = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::varbinary(),
        })
        .unwrap();
        assert_eq!(out, bytes);
    }

    #[test]
    fn float_roundtrip() {
        let v = std::f64::consts::PI;
        let mut buf = Vec::new();
        let _ = Encode::<Dameng>::encode_by_ref(&v, &mut buf).unwrap();
        let decoded: f64 = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::double(),
        })
        .unwrap();
        assert!((decoded - v).abs() < 1e-12);
    }

    #[cfg(feature = "chrono")]
    #[test]
    fn chrono_date_roundtrip() {
        use ::chrono::NaiveDate;
        let d = NaiveDate::from_ymd_opt(2024, 3, 15).unwrap();
        let mut buf = Vec::new();
        let _ = Encode::<Dameng>::encode_by_ref(&d, &mut buf).unwrap();
        let decoded: NaiveDate = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::date(),
        })
        .unwrap();
        assert_eq!(decoded, d);
    }

    #[cfg(feature = "rust_decimal")]
    #[test]
    fn decimal_roundtrip() {
        use ::rust_decimal::Decimal;
        use std::str::FromStr;
        let d = Decimal::from_str("12345.6789").unwrap();
        let mut buf = Vec::new();
        let _ = Encode::<Dameng>::encode_by_ref(&d, &mut buf).unwrap();
        let decoded: Decimal = Decode::<Dameng>::decode(DmValueRef {
            value: Some(&buf),
            type_info: DmTypeInfo::decimal(),
        })
        .unwrap();
        assert_eq!(decoded, d);
    }
}
