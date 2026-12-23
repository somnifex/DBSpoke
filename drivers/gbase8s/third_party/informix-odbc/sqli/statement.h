#pragma once

#include "sqli/connection.h"
#include "sqli/error.h"

#include <cstdint>
#include <deque>
#include <expected>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace ifxsqli {

struct ColumnDesc {
    std::string name;
    int ifxType = 0; ///< base type code, flag bits masked off
    bool notNull = false;
    std::uint32_t encodedLength = 0;
    /// Extended-type identity (BOOLEAN, BLOB/CLOB, UDTs). Sent only on wide
    /// connections; extendedId 0 means an ordinary scalar.
    std::uint32_t extendedId = 0;
    std::string extendedOwnerName;
    std::string extendedTypeName;
};

/// One encoded "?" parameter for SQ_BIND. The driver layer picks the type,
/// encoding and precision field; SqliStatement only serializes it.
struct BindParam {
    /// For extended types this is the bind-side code (e.g.
    /// ifxtype::kBooleanBindType), not the DESCRIBE code.
    int ifxType = 0;
    bool isNull = false;
    std::vector<std::byte> data; ///< empty when isNull
    std::uint16_t precisionField = 0;
    /// Required for extended types; the server hangs waiting for them
    /// otherwise.
    std::optional<std::string> extendedOwnerName;
    std::optional<std::string> extendedTypeName;

    /// BYTE/TEXT only: the real content, streamed after the bind block under
    /// SQ_BBIND, while `data` holds the placeholder descriptor. nullopt for
    /// a NULL value, which sends no stream at all.
    std::optional<std::vector<std::byte>> simpleLobContent;
};

/// Counts "?" markers outside quoted literals and the three Informix
/// comment forms (--, {...} and /*...*/).
[[nodiscard]] std::size_t countParamMarkers(std::string_view sql);

/// A prepared statement and its forward-only cursor:
/// prepare, execute, fetchRow until exhausted, close, release.
class SqliStatement {
public:
    [[nodiscard]] static std::expected<SqliStatement, Error> prepare(SqliConnection& conn, const std::string& sql);

    /// Output columns of a SELECT; empty otherwise. For a non-SELECT with "?"
    /// markers, DESCRIBE reports the parameters in the same slots, and those
    /// are exposed through paramDescs() instead.
    [[nodiscard]] const std::vector<ColumnDesc>& columns() const {
        static const std::vector<ColumnDesc> kEmpty;
        return hasResultSet() ? columns_ : kEmpty;
    }
    [[nodiscard]] int statementType() const { return statementType_; }

    /// Parameter descriptions for a non-SELECT. The server doesn't describe
    /// the parameters of a SELECT.
    [[nodiscard]] const std::vector<ColumnDesc>& paramDescs() const {
        static const std::vector<ColumnDesc> kEmpty;
        return hasResultSet() ? kEmpty : columns_;
    }

    [[nodiscard]] bool hasResultSet() const { return statementType_ == kSelectStatement; }

    /// Number of "?" markers outside string literals and comments.
    [[nodiscard]] std::size_t paramCount() const { return paramCount_; }

    /// See SqliConnection::lastSerialInserted.
    [[nodiscard]] std::optional<std::int64_t> lastSerialInserted() const { return lastSerialInserted_; }
    [[nodiscard]] std::optional<std::int64_t> lastBigSerialInserted() const { return lastBigSerialInserted_; }

    /// Affected rows from the last execute(). Meaningless for a SELECT.
    [[nodiscard]] std::uint32_t rowCount() const { return rowCount_; }

    /// Binds `params` (the caller guarantees params.size() == paramCount())
    /// and then opens the cursor for a SELECT or executes anything else.
    [[nodiscard]] std::expected<void, Error> execute(const std::vector<BindParam>& params = {});

    /// The next row as one raw buffer per column, or nullopt at end of data.
    /// Fetches the next server batch as needed.
    [[nodiscard]] std::expected<std::optional<std::vector<std::vector<std::byte>>>, Error> fetchRow();

    [[nodiscard]] std::expected<void, Error> close();
    [[nodiscard]] std::expected<void, Error> release();

    static constexpr int kSelectStatement = 2;

private:
    explicit SqliStatement(SqliConnection& conn) : conn_(&conn) {}

    [[nodiscard]] std::expected<void, Error> fetchNextBatch();
    [[nodiscard]] std::expected<bool, Error> processResponseBatch();

    SqliConnection* conn_;
    int statementType_ = 0;
    std::uint16_t statementId_ = 0;
    std::size_t paramCount_ = 0;
    std::vector<ColumnDesc> columns_;
    std::string cursorName_;
    bool cursorOpen_ = false;
    bool typeSent_ = false;
    bool exhausted_ = false;
    std::deque<std::vector<std::vector<std::byte>>> pendingRows_;
    std::optional<std::int64_t> lastSerialInserted_;
    std::optional<std::int64_t> lastBigSerialInserted_;
    std::uint32_t rowCount_ = 0;
};

} // namespace ifxsqli
