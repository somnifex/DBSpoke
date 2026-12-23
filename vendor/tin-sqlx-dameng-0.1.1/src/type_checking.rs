#[allow(unused_imports)]
use sqlx_core as sqlx;

use crate::Dameng;

impl_type_checking!(
    Dameng {
        bool,
        String | &str,
        i8,
        i16,
        i32,
        i64,
        f32,
        f64,
        Vec<u8> | &[u8],
    },
    ParamChecking::Weak,
    feature-types: _info => None::<&'static str>,
    datetime-types: {
        chrono: {
            sqlx::types::chrono::NaiveDate,
            sqlx::types::chrono::NaiveTime,
            sqlx::types::chrono::NaiveDateTime,
        },
        time: {},
    },
    numeric-types: {
        bigdecimal: {},
        rust_decimal: {
            rust_decimal::Decimal,
        },
    },
);
