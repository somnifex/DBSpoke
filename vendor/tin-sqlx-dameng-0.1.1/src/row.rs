use std::sync::Arc;

pub(crate) use sqlx_core::row::Row;
use sqlx_core::row::debug_row;

use crate::column::ColumnIndex;
use crate::error::Error;
use crate::{Dameng, DmColumn, DmValueRef};

/// A single result row.
pub struct DmRow {
    pub(crate) columns: Arc<Vec<DmColumn>>,
    pub(crate) column_names: Arc<sqlx_core::HashMap<sqlx_core::ext::ustr::UStr, usize>>,
    pub(crate) values: Vec<Option<Vec<u8>>>,
}

impl Row for DmRow {
    type Database = Dameng;

    fn columns(&self) -> &[DmColumn] {
        &self.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<DmValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        let column = &self.columns[index];
        Ok(DmValueRef {
            value: self.values.get(index).and_then(|v| v.as_deref()),
            type_info: column.type_info.clone(),
        })
    }
}

impl ColumnIndex<DmRow> for &'_ str {
    fn index(&self, row: &DmRow) -> Result<usize, Error> {
        row.column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}

impl std::fmt::Debug for DmRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        debug_row(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::column::Column as _;
    use crate::decode::Decode;
    use crate::{DmTypeInfo, DmValueRef};
    use sqlx_core::HashMap;
    use sqlx_core::ext::ustr::UStr;
    use std::sync::Arc;

    fn sample_row() -> DmRow {
        let columns = Arc::new(vec![
            DmColumn {
                ordinal: 0,
                name: "id".into(),
                type_info: DmTypeInfo::int(),
            },
            DmColumn {
                ordinal: 1,
                name: "name".into(),
                type_info: DmTypeInfo::varchar(),
            },
        ]);
        let mut names = HashMap::new();
        names.insert(UStr::new("id"), 0);
        names.insert(UStr::new("name"), 1);
        DmRow {
            columns,
            column_names: Arc::new(names),
            values: vec![Some(7_i32.to_le_bytes().to_vec()), Some(b"bob".to_vec())],
        }
    }

    #[test]
    fn column_index_by_name_and_ordinal() {
        let row = sample_row();
        assert_eq!(ColumnIndex::index(&"id", &row).unwrap(), 0);
        assert_eq!(ColumnIndex::index(&"name", &row).unwrap(), 1);
        assert!(ColumnIndex::index(&"missing", &row).is_err());
        assert_eq!(row.columns().len(), 2);
        assert_eq!(row.columns()[0].name(), "id");
    }

    #[test]
    fn try_get_raw_decode() {
        let row = sample_row();
        let id: i32 = Decode::decode(row.try_get_raw(0).unwrap()).unwrap();
        let name: String = Decode::decode(row.try_get_raw("name").unwrap()).unwrap();
        assert_eq!(id, 7);
        assert_eq!(name, "bob");
    }

    #[test]
    fn null_value_ref() {
        use crate::value::ValueRef as _;
        let v = DmValueRef {
            value: None,
            type_info: DmTypeInfo::int(),
        };
        assert!(v.is_null());
        assert!(v.as_bytes().is_err());
    }
}
