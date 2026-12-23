use std::{iter::{Extend, IntoIterator}, sync::Arc};

use crate::{PgColumn, statement::PgStatementMetadata};

#[derive(Debug, Default)]
pub struct PgQueryResult {
    pub(super) rows_affected: u64,
    pub(super) metadata: Option<Arc<PgStatementMetadata>>,
}

impl PgQueryResult {
    /// Columns of this result when the simple query returned a row description.
    pub fn columns(&self) -> &[PgColumn] {
        self.metadata.as_ref().map_or(&[], |meta| &meta.columns)
    }

    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

impl Extend<PgQueryResult> for PgQueryResult {
    fn extend<T: IntoIterator<Item = PgQueryResult>>(&mut self, iter: T) {
        for elem in iter {
            self.rows_affected += elem.rows_affected;
        }
    }
}
