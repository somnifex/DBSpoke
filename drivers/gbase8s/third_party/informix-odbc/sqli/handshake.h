#pragma once

#include "sqli/error.h"
#include "sqli/transport.h"

#include <cstddef>
#include <cstdint>
#include <expected>
#include <string>
#include <vector>

namespace ifxsqli {

struct ConnectParams {
    std::string username;
    std::string password;
    std::string serverName; // Informix INFORMIXSERVER (e.g. "informix")
    std::string database;   // optional; empty = no database selected
    std::string appName = "informix-odbc";
};

struct ConnectResult {
    std::string serverVersion;
    std::string serialNumber;
    std::string applicationId;
    std::uint32_t cap1 = 0;
    std::uint32_t cap2 = 0;
    std::uint32_t cap3 = 0;
};

/// Runs the SQLI connect handshake (SLTYPE_CONREQ) on an open socket.
[[nodiscard]] std::expected<ConnectResult, Error> performHandshake(TcpSocket& sock, const ConnectParams& params);

/// The connect request bytes, exposed so tests can compare them against a
/// recorded capture.
[[nodiscard]] std::vector<std::byte> encodeConnectRequest(const ConnectParams& params);

} // namespace ifxsqli
