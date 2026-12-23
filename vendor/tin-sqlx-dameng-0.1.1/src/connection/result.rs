use bytes::Buf;
use dameng_protocol::message::response::{Column, Row};
use dameng_types::encoding::{ServerEncoding, decode_from_server};

use crate::error::{Error, Result};

pub(super) fn take<'a>(data: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (value, remaining) = data
        .split_at_checked(len)
        .ok_or_else(|| Error::Protocol("truncated DM result".into()))?;
    *data = remaining;
    Ok(value)
}

pub(super) fn columns(
    data: &mut &[u8],
    count: u16,
    encoding: ServerEncoding,
) -> Result<Vec<Column>> {
    let mut columns = Vec::new();
    for _ in 0..count {
        let mut fixed = take(data, 32)?;
        let type_code = fixed.get_i32_le();
        let precision = fixed.get_u32_le();
        let scale = fixed.get_i32_le() as i16;
        let nullable = fixed.get_i32_le() != 0;
        let flags = fixed.get_u16_le();
        fixed.advance(6);
        let mut name = || -> Result<String> {
            let len = usize::from(fixed.get_u16_le());
            Ok(decode_from_server(encoding, take(data, len)?))
        };
        let name_value = name()?;
        let type_name = name()?;
        let table_name = name()?;
        let schema_name = name()?;
        let (lob_tab_id, lob_col_id) = if flags & 2 != 0 {
            let mut ids = take(data, 6)?;
            (ids.get_i32_le(), ids.get_i16_le())
        } else {
            (0, 0)
        };
        columns.push(Column {
            name: name_value,
            type_name,
            type_code,
            precision,
            scale,
            nullable,
            display_size: 0,
            table_name,
            schema_name,
            lob_tab_id,
            lob_col_id,
        });
    }
    Ok(columns)
}

pub(super) fn rows(
    mut data: &[u8],
    count: u32,
    columns: &[Column],
    encoding: ServerEncoding,
) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for _ in 0..count {
        let mut prefix = take(&mut data, 10 + 2 * columns.len())?;
        prefix.advance(2);
        let row_id = prefix.get_u16_le();
        let mut values = Vec::with_capacity(columns.len());
        for column in columns {
            let length = take(&mut data, 2)?.get_u16_le();
            if length == 0xfffe {
                values.push(None);
                continue;
            }
            let length = if length == 0xffff {
                take(&mut data, 4)?.get_u32_le() as usize
            } else {
                usize::from(length)
            };
            let value = take(&mut data, length)?;
            match column.type_name.as_str() {
                "VARCHAR" | "CHAR" | "VARCHAR2" | "NCHAR" | "NVARCHAR" | "NVARCHAR2" => {
                    values.push(Some(decode_from_server(encoding, value).into_bytes()));
                }
                _ => values.push(Some(value.to_vec())),
            }
        }
        rows.push(Row { row_id, values });
    }
    Ok(rows)
}
