use std::{iter::{Extend, IntoIterator}, sync::Arc};

use crate::DmColumn;

/// Result of an execute that does not return rows.
#[derive(Debug, Default)]
pub struct DmQueryResult {
    pub(crate) rows_affected: u64,
    pub(crate) columns: Arc<Vec<DmColumn>>,
}

impl DmQueryResult {
    /// Columns of this result set, including when it returned no rows.
    pub fn columns(&self) -> &[DmColumn] {
        &self.columns
    }

    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

impl Extend<DmQueryResult> for DmQueryResult {
    fn extend<T: IntoIterator<Item = DmQueryResult>>(&mut self, iter: T) {
        for elem in iter {
            self.rows_affected += elem.rows_affected;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_sums_rows_affected() {
        let mut total = DmQueryResult { rows_affected: 1, ..Default::default() };
        total.extend([
            DmQueryResult { rows_affected: 2, ..Default::default() },
            DmQueryResult { rows_affected: 3, ..Default::default() },
        ]);
        assert_eq!(total.rows_affected(), 6);
    }
}
