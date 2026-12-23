#pragma once

#include "sqli/error.h"

#include <cstddef>
#include <expected>
#include <span>
#include <string>
#include <vector>

namespace ifxsqli {

/// A blocking TCP or TLS connection with exact-count reads and writes.
class TcpSocket {
public:
#if defined(_WIN32)
    using SocketHandle = unsigned long long; // SOCKET, avoids pulling in winsock2.h here
    static constexpr SocketHandle kInvalid = static_cast<SocketHandle>(~0ULL);
#else
    using SocketHandle = int;
    static constexpr SocketHandle kInvalid = -1;
#endif

    TcpSocket() = default;
    ~TcpSocket();

    TcpSocket(const TcpSocket&) = delete;
    TcpSocket& operator=(const TcpSocket&) = delete;
    TcpSocket(TcpSocket&& other) noexcept;
    TcpSocket& operator=(TcpSocket&& other) noexcept;

    /// `useTls` runs a TLS 1.2+ handshake right after the TCP connect, as an
    /// onsocssl listener expects. The server certificate is verified against
    /// the system CA store and `host`. TLS is available on non-Windows builds
    /// only.
    [[nodiscard]] static std::expected<TcpSocket, Error> connect(const std::string& host, int port,
                                                                 bool useTls = false);

    [[nodiscard]] std::expected<void, Error> writeAll(std::span<const std::byte> data);
    [[nodiscard]] std::expected<void, Error> readExact(std::span<std::byte> out);

    [[nodiscard]] std::expected<std::vector<std::byte>, Error> readExactN(std::size_t n);

    void close();
    [[nodiscard]] bool isOpen() const { return fd_ != kInvalid; }

private:
    explicit TcpSocket(SocketHandle fd) : fd_(fd) {}
    TcpSocket(SocketHandle fd, void* ssl, void* sslCtx) : fd_(fd), ssl_(ssl), sslCtx_(sslCtx) {}

    SocketHandle fd_ = kInvalid;
    // SSL* / SSL_CTX*, kept opaque so this header needs no OpenSSL include.
    void* ssl_ = nullptr;
    void* sslCtx_ = nullptr;
};

} // namespace ifxsqli
