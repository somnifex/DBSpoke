#pragma once

#include "sqli/error.h"
#include "sqli/handshake.h"
#include "sqli/transport.h"

#include <cstddef>
#include <cstdint>
#include <expected>
#include <optional>
#include <span>
#include <string>
#include <vector>

namespace ifxsqli {

/// An authenticated SQLI session over one TCP (or TLS) connection.
class SqliConnection {
public:
    [[nodiscard]] static std::expected<SqliConnection, Error> connect(const std::string& host, int port,
                                                                      const ConnectParams& params);

    /// Sends SQ_EXIT and waits for the server's acknowledgement. Call at most
    /// once; the destructor closes the socket regardless.
    [[nodiscard]] std::expected<void, Error> disconnectOrderly();

    [[nodiscard]] const ConnectResult& serverInfo() const { return info_; }

    /// Whether the server negotiated the wide SQ_PROTOCOLS capability set.
    /// Only bit 50 (4-byte DESCRIBE offsets) is inspected; the related
    /// USVER / 2 GB fetch buffer / fetch-array bits are assumed to follow it,
    /// which holds for every server tested so far.
    [[nodiscard]] bool has4ByteOffsets() const { return has4ByteOffsets_; }

    /// Whether SQ_GETROUTINE uses the named-parameters framing.
    [[nodiscard]] bool namedParametersSupported() const { return namedParametersSupported_; }

    /// Runs a statement with no parameters and no result set (prepare,
    /// execute and release in a single round trip).
    [[nodiscard]] std::expected<void, Error> executeCommand(const std::string& sql);

    [[nodiscard]] std::expected<void, Error> beginTransaction();
    [[nodiscard]] std::expected<void, Error> commitTransaction();
    [[nodiscard]] std::expected<void, Error> rollbackTransaction();

    /// SQ_INSERTDONE's serial values from the last executeCommand. The server
    /// reports 0 here unless the statement was prepared with a generated-keys
    /// request, which this driver doesn't send yet.
    [[nodiscard]] std::optional<std::int64_t> lastSerialInserted() const { return lastSerialInserted_; }
    [[nodiscard]] std::optional<std::int64_t> lastBigSerialInserted() const { return lastBigSerialInserted_; }

    /// Reads a BYTE/TEXT value. `descriptor` is the 56-byte descriptor from
    /// the fetched row, echoed back verbatim (SQ_FETCHBLOB), and the reply's
    /// SQ_BLOB chunks are concatenated. The connection must have no response
    /// in flight; that already holds between fetchRow() calls, because a fetch
    /// drains its batch to SQ_EOT.
    [[nodiscard]] std::expected<std::vector<std::byte>, Error> fetchSimpleLob(std::span<const std::byte> descriptor);

    /// Reads a BLOB/CLOB value. `locatorPayload` is the column's raw row slice
    /// minus its leading null flag: a u32 length (72) and the 72-byte locator.
    /// This makes three round trips: fastpath ifx_lo_open, then SQ_LODATA reads,
    /// then ifx_lo_close.
    [[nodiscard]] std::expected<std::vector<std::byte>, Error> fetchSmartLob(std::span<const std::byte> locatorPayload);

    /// Creates a BLOB/CLOB holding `content` in the sbspace configured for
    /// `tableDotColumn` ("table.column", resolved against the current
    /// database), and returns the new 72-byte locator, ready to bind into an
    /// INSERT/UPDATE.
    ///
    /// Sequence: ifx_lo_col_sbinfo resolves the column's create spec,
    /// ifx_lo_create opens a new LOB, SQ_LODATA writes the content, and
    /// ifx_lo_close releases the descriptor.
    [[nodiscard]] std::expected<std::vector<std::byte>, Error> createSmartLob(std::string_view tableDotColumn,
                                                                              std::span<const std::byte> content);

    [[nodiscard]] TcpSocket& transport() { return sock_; }

private:
    SqliConnection(TcpSocket sock, ConnectResult info, bool has4ByteOffsets, bool namedParametersSupported)
        : sock_(std::move(sock)), info_(std::move(info)), has4ByteOffsets_(has4ByteOffsets),
          namedParametersSupported_(namedParametersSupported) {}

    TcpSocket sock_;
    ConnectResult info_;
    bool has4ByteOffsets_ = false;
    bool namedParametersSupported_ = false;
    std::optional<std::int64_t> lastSerialInserted_;
    std::optional<std::int64_t> lastBigSerialInserted_;
};

} // namespace ifxsqli
