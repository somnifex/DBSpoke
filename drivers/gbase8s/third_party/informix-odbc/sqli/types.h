#pragma once

#include "sqli/error.h"

#include <cstddef>
#include <cstdint>
#include <expected>
#include <optional>
#include <span>
#include <string>
#include <string_view>
#include <vector>

namespace ifxsqli {

/// Informix base type codes as they appear in DESCRIBE's ifxType field
/// (flag bits already masked off).
namespace ifxtype {
inline constexpr int kChar = 0;
inline constexpr int kSmallInt = 1;
inline constexpr int kInteger = 2;
inline constexpr int kFloat = 3;      ///< 8-byte IEEE 754 double
inline constexpr int kSmallFloat = 4; ///< 4-byte IEEE 754 single
inline constexpr int kDecimal = 5;
inline constexpr int kSerial = 6;
inline constexpr int kDate = 7;
inline constexpr int kDatetime = 10;
inline constexpr int kByte = 11; ///< simple large object
inline constexpr int kText = 12; ///< simple large object
inline constexpr int kVarchar = 13;
inline constexpr int kInterval = 14; ///< both classes; the qualifier says which
inline constexpr int kNVarchar = 16;
/// BOOLEAN, BLOB and CLOB all describe as 41 with a nonzero extendedId;
/// ColumnDesc::extendedTypeName tells them apart. Fetching needs the
/// SQ_RETURN_TYPE extended-column encoding.
inline constexpr int kBoolean = 41;
inline constexpr int kLvarchar = 43;
/// Opaque UDT. Smart-LOB locators travel as this, both as fastpath RPC
/// arguments and as ordinary INSERT/UPDATE binds (owner "informix").
inline constexpr int kUdt = 44;
/// The type code SQ_BIND and SQ_RETURN_TYPE expect for BOOLEAN. Not 41.
inline constexpr int kBooleanBindType = 45;
inline constexpr int kBigInt = 52;
inline constexpr int kBigSerial = 53;
} // namespace ifxtype

/// A calendar DATETIME value. Fields outside the column's qualifier are 0.
struct DatetimeValue {
    int year = 0;
    int month = 0;
    int day = 0;
    int hour = 0;
    int minute = 0;
    int second = 0;
    /// Sub-second digits as a zero-padded integer of width fractionDigits:
    /// at FRACTION(3), 5 means .005.
    int fraction = 0;
    int fractionDigits = 0; ///< 1-5, or 0 when the qualifier has no FRACTION
};

/// A DAY-FRACTION class INTERVAL. The sign is kept apart from the magnitudes,
/// matching SQL_INTERVAL_STRUCT. The qualifier's leading field may exceed its
/// usual range (e.g. DAY(5)); later fields are 0-23 / 0-59.
struct IntervalDayFractionValue {
    bool negative = false;
    std::int64_t day = 0;
    std::int64_t hour = 0;
    std::int64_t minute = 0;
    std::int64_t second = 0;
    int fraction = 0;
    int fractionDigits = 0;
};

/// Big-endian two's complement. NULL is the type's minimum value.
[[nodiscard]] std::expected<std::optional<std::int16_t>, Error> decodeSmallInt(std::span<const std::byte> raw);
[[nodiscard]] std::expected<std::optional<std::int32_t>, Error> decodeInteger(std::span<const std::byte> raw);
[[nodiscard]] std::expected<std::optional<std::int64_t>, Error> decodeBigInt(std::span<const std::byte> raw);

/// Big-endian IEEE 754. NULL is all 0xFF bytes, not a minimum-value pattern.
[[nodiscard]] std::expected<std::optional<double>, Error> decodeFloat(std::span<const std::byte> raw);
[[nodiscard]] std::expected<std::optional<float>, Error> decodeSmallFloat(std::span<const std::byte> raw);

// SQ_BIND encoders. NULL is never encoded as a value: the bind record's
// indicator carries it (see BindParam). Each kXxxBindPrecision constant is the
// per-parameter precision field the server expects for that type.

[[nodiscard]] std::vector<std::byte> encodeFloat(double v);
[[nodiscard]] std::vector<std::byte> encodeSmallFloat(float v);
inline constexpr std::uint16_t kFloatBindPrecision = 8;
inline constexpr std::uint16_t kSmallFloatBindPrecision = 4;

[[nodiscard]] std::vector<std::byte> encodeSmallInt(std::int16_t v);
[[nodiscard]] std::vector<std::byte> encodeInteger(std::int32_t v);
[[nodiscard]] std::vector<std::byte> encodeBigInt(std::int64_t v);
/// (max decimal digits << 8) | scale.
inline constexpr std::uint16_t kSmallIntBindPrecision = 0x0500;
inline constexpr std::uint16_t kIntegerBindPrecision = 0x0A00;
inline constexpr std::uint16_t kBigIntBindPrecision = 0x1300;

/// CHAR/VARCHAR bind value: u16 length followed by the raw bytes, unpadded.
/// Unlike the fetch format. The precision field may simply be the string's
/// own length; the server doesn't require it to match the column width.
[[nodiscard]] std::vector<std::byte> encodeChar(std::string_view s);

/// CHAR(n), returned space-padded as stored. NULL is a leading 0x00 byte.
[[nodiscard]] std::expected<std::optional<std::string>, Error> decodeChar(std::span<const std::byte> raw);

/// VARCHAR/NVARCHAR. `raw` is the 1-byte length prefix plus data. NULL is
/// length 1 with a single 0x00, distinct from the empty string (length 0).
[[nodiscard]] std::expected<std::optional<std::string>, Error> decodeVarchar(std::span<const std::byte> raw);

/// BOOLEAN in a fetched row is self-describing, despite DESCRIBE reporting
/// a length of 1:
///   NULL:     `01 00 00 00 00`
///   non-NULL: `00` + u32 length (always 1) + value byte (0/1)
[[nodiscard]] std::expected<std::optional<bool>, Error> decodeBoolean(std::span<const std::byte> raw);

/// BOOLEAN bind value: u32 length (1) + value byte. Bind with
/// ifxtype::kBooleanBindType and extended owner/name "informix"/"boolean".
[[nodiscard]] std::vector<std::byte> encodeBoolean(bool v);
inline constexpr std::uint16_t kBooleanBindPrecision = 1;

/// DATE: big-endian i32 days since 1899-12-31 (NULL is INT32_MIN). Returned
/// and accepted as days since the Unix epoch. The bind format is the same
/// 4 bytes.
[[nodiscard]] std::expected<std::optional<std::int32_t>, Error> decodeDateUnixDays(std::span<const std::byte> raw);
[[nodiscard]] std::vector<std::byte> encodeDateUnixDays(std::int32_t unixDays);

/// Packed DECIMAL(precision, scale): one exponent byte followed by
/// ceil(precision/2) base-100 digit pairs.
///
/// Exponent bit 0x80 marks a positive value and the low 7 bits hold a biased
/// base-100 exponent. A negative value complements those 7 bits and stores
/// the hundred's complement of the mantissa (99 minus each pair, then +1 with
/// carry). The transform is its own inverse. Zero is exponent 0x80 with an
/// all-zero mantissa; NULL is all zero bytes. Returns an exact decimal string.
[[nodiscard]] std::expected<std::optional<std::string>, Error> decodeDecimal(std::span<const std::byte> raw,
                                                                             unsigned precision, unsigned scale);

/// DECIMAL bind value plus the precision field to send with it. For DECIMAL
/// the field is the value's own scale, not the column's.
struct DecimalBindEncoding {
    std::vector<std::byte> data;
    std::uint16_t scale = 0;
};

/// Encodes a literal such as "12345.67" or "-0.01". The bind format prefixes
/// the fetch format with a u16 byte count and uses the narrowest mantissa
/// that holds the digits exactly; the server rescales to the column.
[[nodiscard]] std::expected<DecimalBindEncoding, Error> encodeDecimal(std::string_view decimalLiteral);

/// DATETIME(qualifier) reuses DECIMAL's packed digit pairs, always positive
/// and fixed-point: the digits are the calendar fields concatenated (YEAR
/// takes 4, every other field 2, FRACTION(n) n digits right-padded to an
/// even count).
///
/// `encodedLength` is DESCRIBE's (totalDigits << 8) | qualifier, where the
/// qualifier byte holds start/end TU codes: YEAR=0, MONTH=2, DAY=4, HOUR=6,
/// MINUTE=8, SECOND=10, FRACTION(n)=10+n. NULL is all zero bytes.
[[nodiscard]] std::expected<std::optional<DatetimeValue>, Error> decodeDatetime(std::span<const std::byte> raw,
                                                                                std::uint32_t encodedLength);

/// DATETIME bind value: a u16 length followed by the packed digits, the same
/// framing as encodeDecimal. Fields outside the qualifier are ignored.
[[nodiscard]] std::expected<std::vector<std::byte>, Error> encodeDatetime(const DatetimeValue& value,
                                                                          std::uint32_t encodedLength);

/// YEAR-MONTH class INTERVAL, returned as total months (negative if the
/// interval is negative).
///
/// Unlike DATETIME, INTERVAL uses DECIMAL's floating form on fetch: leading
/// zero digit pairs are stripped, the exponent drops to match, and trailing
/// zero pairs pad back out to the fixed width. Decoding undoes that shift.
/// totalDigits is the leading field's declared width plus (end - start).
/// When totalDigits is odd, the spare digit slot sits at the most
/// significant end. Zero is exponent 0x80 with an all-zero mantissa; NULL is
/// all zero bytes.
[[nodiscard]] std::expected<std::optional<std::int64_t>, Error> decodeIntervalYearMonth(std::span<const std::byte> raw,
                                                                                        std::uint32_t encodedLength);

/// DAY-FRACTION class INTERVAL. Same un-normalization as the YEAR-MONTH
/// class; each field after the leading one contributes two digits, and
/// FRACTION digits follow SECOND as in DATETIME.
[[nodiscard]] std::expected<std::optional<IntervalDayFractionValue>, Error>
decodeIntervalDayFraction(std::span<const std::byte> raw, std::uint32_t encodedLength);

/// INTERVAL bind values are not the inverse of the fetch format: the mantissa
/// is laid out at the qualifier's full field widths, with no leading-zero
/// stripping, and the exponent is always (totalDigits + 10 - end + 1) / 2.
/// The server normalizes on its side.
[[nodiscard]] std::expected<std::vector<std::byte>, Error> encodeIntervalYearMonth(std::int64_t months,
                                                                                   std::uint32_t encodedLength);
/// See encodeIntervalYearMonth. `value.fractionDigits` is ignored; the
/// qualifier alone sets the FRACTION width.
[[nodiscard]] std::expected<std::vector<std::byte>, Error>
encodeIntervalDayFraction(const IntervalDayFractionValue& value, std::uint32_t encodedLength);

/// BYTE/TEXT columns carry a 56-byte descriptor in the row, not the data.
///
/// Known fields (big-endian): tb_start @8, tb_end @12, tb_size @16 (u32,
/// content length), tb_flags @38 (u16). NULL is tb_flags == 1 with every
/// other byte zero. The rest is opaque server state that is echoed back
/// verbatim by SqliConnection::fetchSimpleLob to read the content.
inline constexpr std::size_t kSimpleLobDescriptorSize = 56;

/// SQ_BIND placeholder for a non-NULL BYTE/TEXT parameter: an all-zero
/// descriptor with tb_size set. The content follows as SQ_BLOB chunks.
[[nodiscard]] std::vector<std::byte> encodeSimpleLobPlaceholder(std::uint32_t contentLength);

} // namespace ifxsqli
