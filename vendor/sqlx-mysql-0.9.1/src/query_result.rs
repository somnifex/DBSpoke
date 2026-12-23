use std::{iter::{Extend, IntoIterator}, sync::Arc};

use crate::MySqlColumn;

#[derive(Debug, Default)]
pub struct MySqlQueryResult {
    pub(super) rows_affected: u64,
    pub(super) last_insert_id: u64,
    pub(super) columns: Option<Arc<Vec<MySqlColumn>>>,
}

impl MySqlQueryResult {
    /// Columns of this result set, including when it returned no rows.
    pub fn columns(&self) -> &[MySqlColumn] {
        self.columns.as_deref().map_or(&[], Vec::as_slice)
    }

    pub fn last_insert_id(&self) -> u64 {
        self.last_insert_id
    }

    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

impl Extend<MySqlQueryResult> for MySqlQueryResult {
    fn extend<T: IntoIterator<Item = MySqlQueryResult>>(&mut self, iter: T) {
        for elem in iter {
            self.rows_affected += elem.rows_affected;
            self.last_insert_id = elem.last_insert_id;
        }
    }
}
