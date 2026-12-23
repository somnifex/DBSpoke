use bytes::{Buf, Bytes};

use crate::error::Error;
use crate::io::ProtocolDecode;

// https://dev.mysql.com/doc/internals/en/com-stmt-prepare-response.html#packet-COM_STMT_PREPARE_OK

#[derive(Debug)]
pub(crate) struct PrepareOk {
    pub(crate) statement_id: u32,
    pub(crate) columns: u16,
    pub(crate) params: u16,
    #[allow(unused)]
    pub(crate) warnings: u16,
}

impl ProtocolDecode<'_, bool> for PrepareOk {
    fn decode_with(buf: Bytes, doris: bool) -> Result<Self, Error> {
        let size = if doris && buf.len() == 10 { 10 } else { 12 };

        let mut slice = buf.get(..size).ok_or_else(|| {
            err_protocol!("PrepareOk expected 12 bytes but got {} bytes", buf.len())
        })?;

        let status = slice.get_u8();
        if status != 0x00 {
            return Err(err_protocol!(
                "expected 0x00 (COM_STMT_PREPARE_OK) but found 0x{:02x}",
                status
            ));
        }

        let statement_id = slice.get_u32_le();
        let columns = slice.get_u16_le();
        let params = slice.get_u16_le();

        slice.advance(1); // reserved: string<1>

        let warnings = if size == 10 { 0 } else { slice.get_u16_le() };

        Ok(Self {
            statement_id,
            columns,
            params,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_short_prepare_only_for_doris() {
        let packet = Bytes::from_static(&[0, 0, 0, 0, 128, 0, 0, 1, 0, 0]);
        assert!(PrepareOk::decode_with(packet.clone(), false).is_err());
        let decoded = PrepareOk::decode_with(packet, true).unwrap();
        assert_eq!(decoded.statement_id, 0x80000000);
        assert_eq!(decoded.columns, 0);
        assert_eq!(decoded.params, 1);
        assert_eq!(decoded.warnings, 0);
    }

    #[test]
    fn preserves_standard_prepare_warning_count() {
        let packet = Bytes::from_static(&[0, 7, 0, 0, 0, 1, 0, 1, 0, 0, 2, 0]);
        for doris in [false, true] {
            let decoded = PrepareOk::decode_with(packet.clone(), doris).unwrap();
            assert_eq!(decoded.statement_id, 7);
            assert_eq!(decoded.columns, 1);
            assert_eq!(decoded.params, 1);
            assert_eq!(decoded.warnings, 2);
        }
    }
}
