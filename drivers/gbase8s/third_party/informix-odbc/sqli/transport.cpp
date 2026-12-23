#include "sqli/transport.h"

#if defined(_WIN32)
#include <winsock2.h>
#include <ws2tcpip.h>
#pragma comment(lib, "ws2_32.lib")
#else
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#if !defined(DBSPOKE_SQLI_PLAINTEXT)
#include <openssl/err.h>
#include <openssl/ssl.h>
#endif
#include <sys/socket.h>
#include <unistd.h>
#endif

#include <cstdio>
#include <cstring>

namespace ifxsqli {

namespace {

#if defined(_WIN32)
struct WinsockInit {
    WinsockInit() {
        WSADATA data;
        WSAStartup(MAKEWORD(2, 2), &data);
    }
    ~WinsockInit() { WSACleanup(); }
};

void ensureWinsock() {
    static WinsockInit init;
    (void)init;
}

SOCKET toNative(TcpSocket::SocketHandle h) {
    return static_cast<SOCKET>(h);
}
TcpSocket::SocketHandle fromNative(SOCKET s) {
    return static_cast<TcpSocket::SocketHandle>(s);
}
#else
int toNative(TcpSocket::SocketHandle h) {
    return h;
}
TcpSocket::SocketHandle fromNative(int s) {
    return s;
}
#endif

Error lastSocketError(const std::string& what) {
#if defined(_WIN32)
    int code = WSAGetLastError();
#else
    int code = errno;
#endif
    return Error{ErrorKind::Transport, what + " (errno " + std::to_string(code) + ")"};
}

#if !defined(_WIN32) && !defined(DBSPOKE_SQLI_PLAINTEXT)
// Describes why an SSL_connect/read/write call returned `ret` <= 0.
Error sslError(SSL* ssl, int ret, const std::string& what) {
    int code = SSL_get_error(ssl, ret);
    if (code == SSL_ERROR_ZERO_RETURN) {
        return Error{ErrorKind::Transport, what + ": TLS connection closed by peer"};
    }
    unsigned long e = ERR_get_error();
    char buf[256] = {};
    if (e != 0) {
        ERR_error_string_n(e, buf, sizeof(buf));
    } else {
        std::snprintf(buf, sizeof(buf), "SSL_get_error=%d", code);
    }
    return Error{ErrorKind::Transport, what + ": " + buf};
}
#endif

} // namespace

TcpSocket::~TcpSocket() {
    close();
}

TcpSocket::TcpSocket(TcpSocket&& other) noexcept : fd_(other.fd_), ssl_(other.ssl_), sslCtx_(other.sslCtx_) {
    other.fd_ = kInvalid;
    other.ssl_ = nullptr;
    other.sslCtx_ = nullptr;
}

TcpSocket& TcpSocket::operator=(TcpSocket&& other) noexcept {
    if (this != &other) {
        close();
        fd_ = other.fd_;
        ssl_ = other.ssl_;
        sslCtx_ = other.sslCtx_;
        other.fd_ = kInvalid;
        other.ssl_ = nullptr;
        other.sslCtx_ = nullptr;
    }
    return *this;
}

std::expected<TcpSocket, Error> TcpSocket::connect(const std::string& host, int port, bool useTls) {
#if defined(_WIN32)
    ensureWinsock();
#endif
#if defined(_WIN32) || defined(DBSPOKE_SQLI_PLAINTEXT)
    if (useTls) {
        return std::unexpected(Error{ErrorKind::Transport, "TLS is not available in this SQLI build"});
    }
#endif

    addrinfo hints{};
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;

    addrinfo* result = nullptr;
    const std::string portStr = std::to_string(port);
    int rc = getaddrinfo(host.c_str(), portStr.c_str(), &hints, &result);
    if (rc != 0 || result == nullptr) {
        return std::unexpected(Error{ErrorKind::Transport, "DNS/address resolution failed for " + host});
    }

    SocketHandle fd = kInvalid;
    for (addrinfo* ai = result; ai != nullptr; ai = ai->ai_next) {
#if defined(_WIN32)
        SOCKET s = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (s == INVALID_SOCKET) continue;
        if (::connect(s, ai->ai_addr, static_cast<int>(ai->ai_addrlen)) == 0) {
            fd = fromNative(s);
            break;
        }
        closesocket(s);
#else
        int s = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (s < 0) continue;
        if (::connect(s, ai->ai_addr, ai->ai_addrlen) == 0) {
            fd = fromNative(s);
            break;
        }
        ::close(s);
#endif
    }
    freeaddrinfo(result);

    if (fd == kInvalid) {
        return std::unexpected(lastSocketError("connect() failed for " + host + ":" + portStr));
    }

    // TCP_NODELAY: the SQLI framing is small-message/round-trip heavy.
    int one = 1;
    setsockopt(toNative(fd), IPPROTO_TCP, TCP_NODELAY, reinterpret_cast<const char*>(&one), sizeof(one));

#if !defined(_WIN32) && !defined(DBSPOKE_SQLI_PLAINTEXT)
    if (useTls) {
        SSL_CTX* ctx = SSL_CTX_new(TLS_client_method());
        if (!ctx) {
            ::close(toNative(fd));
            return std::unexpected(Error{ErrorKind::Transport, "SSL_CTX_new failed"});
        }
        SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, nullptr);
        SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION);
        if (SSL_CTX_set_default_verify_paths(ctx) != 1) {
            SSL_CTX_free(ctx);
            ::close(toNative(fd));
            return std::unexpected(Error{ErrorKind::Transport, "could not load the system CA store"});
        }
        SSL* ssl = SSL_new(ctx);
        if (!ssl) {
            SSL_CTX_free(ctx);
            ::close(toNative(fd));
            return std::unexpected(Error{ErrorKind::Transport, "SSL_new failed"});
        }
        SSL_set_fd(ssl, toNative(fd));
        SSL_set_tlsext_host_name(ssl, host.c_str());
        SSL_set1_host(ssl, host.c_str());
        int r = SSL_connect(ssl);
        if (r != 1) {
            auto err = sslError(ssl, r, "TLS handshake failed");
            SSL_free(ssl);
            SSL_CTX_free(ctx);
            ::close(toNative(fd));
            return std::unexpected(err);
        }
        return TcpSocket(fd, ssl, ctx);
    }
#endif

    return TcpSocket(fd);
}

std::expected<void, Error> TcpSocket::writeAll(std::span<const std::byte> data) {
    std::size_t sent = 0;
    while (sent < data.size()) {
#if !defined(_WIN32) && !defined(DBSPOKE_SQLI_PLAINTEXT)
        if (ssl_) {
            int n = SSL_write(static_cast<SSL*>(ssl_), data.data() + sent, static_cast<int>(data.size() - sent));
            if (n <= 0) return std::unexpected(sslError(static_cast<SSL*>(ssl_), n, "SSL_write failed"));
            sent += static_cast<std::size_t>(n);
            continue;
        }
#endif
#if defined(_WIN32)
        int n = send(toNative(fd_), reinterpret_cast<const char*>(data.data() + sent),
                     static_cast<int>(data.size() - sent), 0);
        if (n == SOCKET_ERROR) return std::unexpected(lastSocketError("send() failed"));
#else
        ssize_t n = ::send(toNative(fd_), data.data() + sent, data.size() - sent, 0);
        if (n < 0) return std::unexpected(lastSocketError("send() failed"));
#endif
        sent += static_cast<std::size_t>(n);
    }
    return {};
}

std::expected<void, Error> TcpSocket::readExact(std::span<std::byte> out) {
    std::size_t received = 0;
    while (received < out.size()) {
#if !defined(_WIN32) && !defined(DBSPOKE_SQLI_PLAINTEXT)
        if (ssl_) {
            int n = SSL_read(static_cast<SSL*>(ssl_), out.data() + received, static_cast<int>(out.size() - received));
            if (n <= 0) return std::unexpected(sslError(static_cast<SSL*>(ssl_), n, "SSL_read failed"));
            received += static_cast<std::size_t>(n);
            continue;
        }
#endif
#if defined(_WIN32)
        int n = recv(toNative(fd_), reinterpret_cast<char*>(out.data() + received),
                     static_cast<int>(out.size() - received), 0);
        if (n == SOCKET_ERROR) return std::unexpected(lastSocketError("recv() failed"));
#else
        ssize_t n = ::recv(toNative(fd_), out.data() + received, out.size() - received, 0);
        if (n < 0) return std::unexpected(lastSocketError("recv() failed"));
#endif
        if (n == 0) {
            return std::unexpected(Error{ErrorKind::Transport, "connection closed by peer"});
        }
        received += static_cast<std::size_t>(n);
    }
    return {};
}

std::expected<std::vector<std::byte>, Error> TcpSocket::readExactN(std::size_t n) {
    if (n > 16 * 1024 * 1024) {
        return std::unexpected(Error{ErrorKind::Protocol, "SQLI payload exceeds the read limit"});
    }
    std::vector<std::byte> buf(n);
    auto r = readExact(buf);
    if (!r) return std::unexpected(r.error());
    return buf;
}

void TcpSocket::close() {
#if !defined(_WIN32) && !defined(DBSPOKE_SQLI_PLAINTEXT)
    if (ssl_) {
        // Best effort; close() has no way to report failure.
        SSL_shutdown(static_cast<SSL*>(ssl_));
        SSL_free(static_cast<SSL*>(ssl_));
        ssl_ = nullptr;
    }
    if (sslCtx_) {
        SSL_CTX_free(static_cast<SSL_CTX*>(sslCtx_));
        sslCtx_ = nullptr;
    }
#endif
    if (fd_ != kInvalid) {
#if defined(_WIN32)
        closesocket(toNative(fd_));
#else
        ::close(toNative(fd_));
#endif
        fd_ = kInvalid;
    }
}

} // namespace ifxsqli
