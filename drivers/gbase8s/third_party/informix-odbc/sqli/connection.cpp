#include "sqli/connection.h"

#include "sqli/byte_io.h"
#include "sqli/protocol.h"
#include "sqli/types.h"

#include <algorithm>
#include <array>
#include <cstdio>
#include <optional>
#include <utility>

namespace ifxsqli {

namespace {
constexpr std::uint16_t kSqExit = 56;
constexpr std::uint16_t kSqEot = 12;
constexpr std::uint16_t kSqXactStat = 99;
constexpr std::uint16_t kOpSelectDatabase = 36;

// Client capability offer for SQ_PROTOCOLS. The server replies with the
// intersection of this and what it supports.
constexpr std::uint8_t kClientProtocols[8] = {0xFF, 0xFC, 0x7F, 0xFC, 0x3C, 0x8C, 0xAA, 0x97};

std::expected<std::uint16_t, Error> readU16(TcpSocket& sock) {
    auto b = sock.readExactN(2);
    if (!b) return std::unexpected(b.error());
    ByteReader r(*b);
    return r.u16();
}

std::expected<std::uint32_t, Error> readU32(TcpSocket& sock) {
    auto b = sock.readExactN(4);
    if (!b) return std::unexpected(b.error());
    ByteReader r(*b);
    return r.u32();
}

// u16 length, bytes, and one pad byte when the length is odd.
std::expected<std::string, Error> readIfxChar2(TcpSocket& sock) {
    auto lenR = readU16(sock);
    if (!lenR) return std::unexpected(lenR.error());
    std::uint16_t n = *lenR;
    std::string s;
    if (n > 0) {
        auto data = sock.readExactN(n);
        if (!data) return std::unexpected(data.error());
        s.assign(reinterpret_cast<const char*>(data->data()), n);
    }
    if (n & 1) {
        auto pad = sock.readExactN(1);
        if (!pad) return std::unexpected(pad.error());
    }
    return s;
}

// Reads an SQ_ERROR body (the tag already consumed) into an Error.
std::expected<Error, Error> readErrorRecord(TcpSocket& sock) {
    auto sqlcodeRaw = readU16(sock);
    if (!sqlcodeRaw) return std::unexpected(sqlcodeRaw.error());
    auto sqlcode = static_cast<std::int16_t>(*sqlcodeRaw);
    if (!readU16(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (isamcode)"});
    if (!readU32(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (offset)"});
    std::string message;
    if (sqlcode != -368) {
        auto msg = readIfxChar2(sock);
        if (!msg) return std::unexpected(msg.error());
        message = *msg;
    }
    return Error{ErrorKind::Server, "sqlcode " + std::to_string(sqlcode) + ": " + message};
}

// Reads a reply that may carry DONE, COST, XACTSTAT and ERROR records up to
// SQ_EOT. Anything else is a protocol error rather than a silent desync.
std::expected<void, Error> readSimpleReply(TcpSocket& sock) {
    std::optional<Error> pendingError;
    for (;;) {
        auto tag = readU16(sock);
        if (!tag) return std::unexpected(tag.error());
        if (*tag == kSqEot) break;

        switch (*tag) {
            case opcode::kDone: {
                if (!readU16(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (warnings)"});
                if (!readU32(sock) || !readU32(sock) || !readU32(sock)) {
                    return std::unexpected(Error{ErrorKind::Transport, "read failed (done fields)"});
                }
                break;
            }
            case opcode::kCost: {
                auto b = sock.readExactN(8);
                if (!b) return std::unexpected(b.error());
                break;
            }
            case opcode::kError: {
                auto err = readErrorRecord(sock);
                if (!err) return std::unexpected(err.error());
                pendingError = *err;
                break;
            }
            case kSqXactStat: {
                if (!readU16(sock) || !readU16(sock) || !readU16(sock)) {
                    return std::unexpected(Error{ErrorKind::Transport, "read failed (xactstat fields)"});
                }
                break;
            }
            default:
                return std::unexpected(
                    Error{ErrorKind::Protocol, "unexpected tag " + std::to_string(*tag) + " in command reply"});
        }
    }

    if (pendingError) return std::unexpected(*pendingError);
    return {};
}

// SQ_PROTOCOLS must be followed by a separate bare SQ_EOT, or the server
// never replies. The reply carries its own trailing SQ_EOT.
struct ProtocolCapabilities {
    bool has4ByteOffsets = false;
    // Bit 52 (byte 6, 0x08): SQ_GETROUTINE uses named-parameters framing.
    bool namedParametersSupported = false;
};

std::expected<ProtocolCapabilities, Error> negotiateProtocols(TcpSocket& sock) {
    ByteWriter w;
    w.u16(opcode::kProtocols);
    w.u16(static_cast<std::uint16_t>(sizeof(kClientProtocols)));
    for (auto b : kClientProtocols) w.u8(b);
    w.u16(kSqEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag != opcode::kProtocols) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_PROTOCOLS"});
    }

    auto len = readU16(sock);
    if (!len) return std::unexpected(len.error());
    auto data = sock.readExactN(*len);
    if (!data) return std::unexpected(data.error());
    if (*len & 1) {
        auto pad = sock.readExactN(1);
        if (!pad) return std::unexpected(pad.error());
    }

    auto eot = readU16(sock);
    if (!eot) return std::unexpected(eot.error());
    if (*eot != kSqEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_PROTOCOLS reply"});
    }

    ProtocolCapabilities caps;
    if (data->size() > 6) {
        unsigned char byte6 = std::to_integer<unsigned char>((*data)[6]);
        // Bit 50 (byte 6, 0x20): 4-byte offsets in DESCRIBE, TUPLE and friends.
        caps.has4ByteOffsets = (byte6 & 0x20) != 0;
        caps.namedParametersSupported = (byte6 & 0x08) != 0;
    }
    return caps;
}

// SQ_INFO / INFO_ENV. The server rejects an empty set (-208). DBDATE is pinned
// to Y4MD- so date literals parse the same regardless of server defaults.
std::expected<void, Error> sendEnv(TcpSocket& sock) {
    constexpr std::uint16_t kOpInfo = 81;
    constexpr std::uint16_t kInfoEnv = 6;
    ByteWriter w;
    w.u16(kOpInfo);
    w.u16(kInfoEnv);
    w.u16(54);
    w.u16(12); // longest name, "SUBQCACHESZ" padded to even
    w.u16(6);  // longest value, "Y4MD-" padded to even
    w.ifxChar2("DBTEMP");
    w.ifxChar2("/tmp");
    w.ifxChar2("SUBQCACHESZ");
    w.ifxChar2("10");
    w.ifxChar2("DBDATE");
    w.ifxChar2("Y4MD-");
    w.u16(0); // INFO_DONE: empty name
    w.u16(0); // INFO_DONE: empty value
    w.u16(kSqEot);
    if (auto r = sock.writeAll(w.view()); !r) return r;

    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag == opcode::kError) {
        auto err = readErrorRecord(sock);
        if (!err) return std::unexpected(err.error());
        return std::unexpected(*err);
    }
    if (*tag != kSqEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_INFO/INFO_ENV reply"});
    }
    return {};
}

// SQ_DBOPEN. The reply is DONE or ERROR, so a bad database name fails the
// connect instead of the first statement.
std::expected<void, Error> selectDatabase(TcpSocket& sock, const std::string& database) {
    ByteWriter w;
    w.u16(kOpSelectDatabase);
    w.ifxChar2(database);
    w.u16(0);
    w.u16(kSqEot);
    if (auto r = sock.writeAll(w.view()); !r) return r;

    return readSimpleReply(sock);
}

} // namespace

std::expected<void, Error> SqliConnection::executeCommand(const std::string& sql) {
    ByteWriter w;
    w.u16(opcode::kCommand);
    // "# of values" is u32 on wide connections, u16 otherwise.
    if (has4ByteOffsets_) {
        w.u32(0);
    } else {
        w.u16(0);
    }
    w.ifxChar2(sql);
    w.u16(opcode::kNonCursorDescribe);
    w.u16(opcode::kExecute);
    w.u16(opcode::kRelease);
    w.u16(opcode::kEot);
    if (auto r = sock_.writeAll(w.view()); !r) return r;

    lastSerialInserted_.reset();
    lastBigSerialInserted_.reset();

    std::optional<Error> pendingError;
    for (;;) {
        auto tag = readU16(sock_);
        if (!tag) return std::unexpected(tag.error());
        if (*tag == opcode::kEot) break;

        switch (*tag) {
            case opcode::kDescribe: {
                if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (statementType)"});
                if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (statementId)"});
                if (!readU32(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (estCost)"});
                if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (tupleSize)"});
                auto nfields = readU16(sock_);
                if (!nfields) return std::unexpected(nfields.error());

                std::uint32_t stringTableSize;
                if (has4ByteOffsets_) {
                    auto v = readU32(sock_);
                    if (!v) return std::unexpected(v.error());
                    stringTableSize = *v;
                } else {
                    auto v = readU16(sock_);
                    if (!v) return std::unexpected(v.error());
                    stringTableSize = *v;
                }

                for (std::uint16_t i = 0; i < *nfields; ++i) {
                    if (has4ByteOffsets_) {
                        if (!readU32(sock_))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (field index)"});
                    } else {
                        if (!readU16(sock_))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (field index)"});
                    }
                    if (has4ByteOffsets_) {
                        if (!readU32(sock_))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (column start)"});
                    } else {
                        if (!readU16(sock_))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (column start)"});
                    }
                    if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (colType)"});
                    if (has4ByteOffsets_) {
                        if (!readU32(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (extId)"});
                        if (auto owner = readIfxChar2(sock_); !owner) return std::unexpected(owner.error());
                        if (auto extName = readIfxChar2(sock_); !extName) return std::unexpected(extName.error());
                        if (!readU16(sock_) || !readU16(sock_)) {
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (reference/alignment)"});
                        }
                        if (!readU32(sock_) || !readU32(sock_)) {
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (sourceType/encLen)"});
                        }
                    } else {
                        if (!readU16(sock_))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (encLen)"});
                    }
                }
                if (stringTableSize > 0) {
                    auto strtab = sock_.readExactN(stringTableSize);
                    if (!strtab) return std::unexpected(strtab.error());
                    if (stringTableSize & 1) {
                        auto pad = sock_.readExactN(1);
                        if (!pad) return std::unexpected(pad.error());
                    }
                }
                break;
            }
            case opcode::kDone: {
                if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (warnings)"});
                if (!readU32(sock_) || !readU32(sock_) || !readU32(sock_)) {
                    return std::unexpected(Error{ErrorKind::Transport, "read failed (done fields)"});
                }
                break;
            }
            case opcode::kCost: {
                auto b = sock_.readExactN(8);
                if (!b) return std::unexpected(b.error());
                break;
            }
            case opcode::kError: {
                auto err = readErrorRecord(sock_);
                if (!err) return std::unexpected(err.error());
                pendingError = *err;
                break;
            }
            case opcode::kInsertDone: {
                // 10-byte legacy serial8 followed by an 8-byte bigserial.
                auto serial8 = sock_.readExactN(10);
                if (!serial8) return std::unexpected(serial8.error());
                lastSerialInserted_ = decodeLegacyLongInt(*serial8);

                auto bigSerial = sock_.readExactN(8);
                if (!bigSerial) return std::unexpected(bigSerial.error());
                ByteReader r(*bigSerial);
                std::uint32_t hi = r.u32();
                std::uint32_t lo = r.u32();
                lastBigSerialInserted_ = static_cast<std::int64_t>((static_cast<std::uint64_t>(hi) << 32) | lo);
                break;
            }
            default: return std::unexpected(Error{ErrorKind::Protocol, "unrecognized tag in executeCommand response"});
        }
    }

    if (pendingError) return std::unexpected(*pendingError);
    return {};
}

std::expected<std::vector<std::byte>, Error> SqliConnection::fetchSimpleLob(std::span<const std::byte> descriptor) {
    ByteWriter w;
    w.u16(opcode::kFetchBlob);
    w.bytes(descriptor);
    w.u16(opcode::kEot);
    if (auto r = sock_.writeAll(w.view()); !r) return std::unexpected(r.error());

    std::vector<std::byte> result;
    std::optional<Error> pendingError;
    for (;;) {
        auto tag = readU16(sock_);
        if (!tag) return std::unexpected(tag.error());
        if (*tag == opcode::kEot) break;

        switch (*tag) {
            case opcode::kBlob: {
                auto len = readU16(sock_);
                if (!len) return std::unexpected(len.error());
                if (*len > 0) {
                    if (result.size() + *len > 8 * 1024 * 1024) {
                        return std::unexpected(Error{ErrorKind::Protocol, "SQLI LOB exceeds the read limit"});
                    }
                    auto chunk = sock_.readExactN(*len);
                    if (!chunk) return std::unexpected(chunk.error());
                    result.insert(result.end(), chunk->begin(), chunk->end());
                    if (*len & 1) {
                        auto pad = sock_.readExactN(1);
                        if (!pad) return std::unexpected(pad.error());
                    }
                }
                break;
            }
            case opcode::kError: {
                auto err = readErrorRecord(sock_);
                if (!err) return std::unexpected(err.error());
                pendingError = *err;
                break;
            }
            default: return std::unexpected(Error{ErrorKind::Protocol, "unrecognized tag in fetchSimpleLob response"});
        }
    }

    if (pendingError) return std::unexpected(*pendingError);
    return result;
}

namespace {

// SQ_GETROUTINE resolves a signature to a routine handle and echoes the
// database name, which SQ_EXFPROUTINE needs verbatim. The signature uses a
// 4-byte length prefix (capability bit 62, set on every server seen); the
// echoed name uses the usual 2-byte one.
std::expected<std::pair<std::string, std::int32_t>, Error> getRoutineHandle(TcpSocket& sock,
                                                                            const std::string& signature) {
    ByteWriter w;
    w.u16(opcode::kGetRoutine);
    w.u8(0); // look up by signature, not by cached id
    w.ifxChar4(signature);
    w.u16(0); // no parameter metadata
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag == opcode::kError) {
        auto err = readErrorRecord(sock);
        if (!err) return std::unexpected(err.error());
        return std::unexpected(*err);
    }
    if (*tag != opcode::kGetRoutine) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_GETROUTINE"});
    }

    auto dbName = readIfxChar2(sock);
    if (!dbName) return std::unexpected(dbName.error());
    auto handle = readU32(sock);
    if (!handle) return std::unexpected(handle.error());

    auto eot = readU16(sock);
    if (!eot) return std::unexpected(eot.error());
    if (*eot != opcode::kEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_GETROUTINE reply"});
    }

    return std::make_pair(*dbName, static_cast<std::int32_t>(*handle));
}

// Plain INTEGER fastpath argument, with the same 0x0A00 precision as an
// ordinary INTEGER bind.
void appendFastPathIntParam(ByteWriter& w, std::int32_t value) {
    w.u16(ifxtype::kInteger);
    w.u16(0);
    w.u16(kIntegerBindPrecision);
    w.bytes(encodeInteger(value));
}

// Extended-type fastpath argument: type, empty owner, type name, indicator,
// precision 0, then a u32-length-prefixed payload padded to even. Covers blob
// locators, ifx_lo_spec and lvarchar.
void appendFastPathExtendedParam(ByteWriter& w, std::uint16_t type, std::string_view typeName,
                                 std::span<const std::byte> payload) {
    w.u16(type);
    w.ifxChar2("");
    w.ifxChar2(typeName);
    w.u16(0);
    w.u16(0); // precision
    w.u32(static_cast<std::uint32_t>(payload.size()));
    w.bytes(payload);
    if (payload.size() & 1) w.u8(0);
}

// A locator argument. `payload` already carries its u32 length, so it must not
// be wrapped a second time (the server answers -937). ifx_lo_open is declared
// on blob, so the type name is "blob" for CLOB columns too.
void appendFastPathLocatorParam(ByteWriter& w, std::span<const std::byte> payload) {
    w.u16(ifxtype::kUdt);
    w.ifxChar2("");
    w.ifxChar2("blob");
    w.u16(0);
    w.u16(0); // precision
    w.bytes(payload);
    if (payload.size() & 1) w.u8(0);
}

void appendFastPathLvarcharParam(ByteWriter& w, std::string_view text) {
    appendFastPathExtendedParam(w, ifxtype::kLvarchar, "lvarchar",
                                std::as_bytes(std::span<const char>(text.data(), text.size())));
}

// SQ_EXFPROUTINE header and the embedded bind block go out as one write
// with a single trailing SQ_EOT.
std::expected<void, Error> sendExfpRoutine(TcpSocket& sock, const std::string& dbName, std::int32_t handle,
                                           std::span<const std::byte> paramBodies, std::uint16_t paramCount) {
    ByteWriter w;
    w.u16(opcode::kExfpRoutine);
    w.ifxChar2(dbName);
    w.u32(static_cast<std::uint32_t>(handle));
    w.u16(paramCount);
    w.u16(0);
    w.u16(opcode::kBind);
    w.u16(paramCount);
    w.bytes(paramBodies);
    w.u16(opcode::kEot);
    return sock.writeAll(w.view());
}

// SQ_FPROUTINE reply with a single INTEGER return value.
std::expected<std::int32_t, Error> receiveFpRoutineIntReturn(TcpSocket& sock) {
    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag == opcode::kError) {
        auto err = readErrorRecord(sock);
        if (!err) return std::unexpected(err.error());
        return std::unexpected(*err);
    }
    if (*tag != opcode::kFpRoutine) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_EXFPROUTINE"});
    }

    auto count = readU16(sock);
    if (!count) return std::unexpected(count.error());
    if (*count != 1) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected SQ_FPROUTINE return count"});
    }

    auto type = readU16(sock);
    if (!type) return std::unexpected(type.error());
    if (*type != ifxtype::kInteger) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected SQ_FPROUTINE return type"});
    }

    auto ind = readU16(sock);
    if (!ind) return std::unexpected(ind.error());
    if (!readU16(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (fproutine return precision)"});

    std::int32_t value = 0;
    if (static_cast<std::int16_t>(*ind) != -1) {
        auto v = readU32(sock);
        if (!v) return std::unexpected(v.error());
        value = static_cast<std::int32_t>(*v);
    }

    auto eot = readU16(sock);
    if (!eot) return std::unexpected(eot.error());
    if (*eot != opcode::kEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_FPROUTINE reply"});
    }

    return value;
}

// One extended-type return value: type, owner, name, indicator, precision,
// then a length-prefixed payload. A NULL yields an empty vector.
std::expected<std::vector<std::byte>, Error> readFpRoutineExtendedValue(TcpSocket& sock) {
    auto type = readU16(sock);
    if (!type) return std::unexpected(type.error());
    if (*type <= 18) {
        return std::unexpected(Error{ErrorKind::Protocol, "expected an extended-type SQ_FPROUTINE return value"});
    }
    auto owner = readIfxChar2(sock);
    if (!owner) return std::unexpected(owner.error());
    auto typeName = readIfxChar2(sock);
    if (!typeName) return std::unexpected(typeName.error());
    auto ind = readU16(sock);
    if (!ind) return std::unexpected(ind.error());
    if (!readU16(sock)) {
        return std::unexpected(Error{ErrorKind::Transport, "read failed (fproutine return precision)"});
    }
    if (static_cast<std::int16_t>(*ind) == -1) {
        return std::vector<std::byte>{};
    }
    auto len = readU32(sock);
    if (!len) return std::unexpected(len.error());
    auto data = sock.readExactN(*len);
    if (!data) return std::unexpected(data.error());
    if (*len & 1) {
        auto pad = sock.readExactN(1);
        if (!pad) return std::unexpected(pad.error());
    }
    return *data;
}

// SQ_FPROUTINE reply with an extended value followed by an INTEGER, as
// returned by ifx_lo_col_sbinfo (spec, status) and ifx_lo_create (locator, fd).
std::expected<std::pair<std::vector<std::byte>, std::int32_t>, Error> receiveExtendedPlusIntReply(TcpSocket& sock) {
    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag == opcode::kError) {
        auto err = readErrorRecord(sock);
        if (!err) return std::unexpected(err.error());
        return std::unexpected(*err);
    }
    if (*tag != opcode::kFpRoutine) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_EXFPROUTINE"});
    }
    auto count = readU16(sock);
    if (!count) return std::unexpected(count.error());
    if (*count != 2) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected SQ_FPROUTINE return count"});
    }

    auto extended = readFpRoutineExtendedValue(sock);
    if (!extended) return std::unexpected(extended.error());

    auto intType = readU16(sock);
    if (!intType) return std::unexpected(intType.error());
    if (*intType != ifxtype::kInteger) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected second SQ_FPROUTINE return type"});
    }
    auto intInd = readU16(sock);
    if (!intInd) return std::unexpected(intInd.error());
    if (!readU16(sock)) {
        return std::unexpected(Error{ErrorKind::Transport, "read failed (fproutine second return precision)"});
    }
    std::int32_t intValue = 0;
    if (static_cast<std::int16_t>(*intInd) != -1) {
        auto v = readU32(sock);
        if (!v) return std::unexpected(v.error());
        intValue = static_cast<std::int32_t>(*v);
    }

    auto eot = readU16(sock);
    if (!eot) return std::unexpected(eot.error());
    if (*eot != opcode::kEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_FPROUTINE reply"});
    }
    return std::make_pair(*extended, intValue);
}

// Default ifx_lo_spec: "da da fe ed" magic followed by use-default sentinels.
// ifx_lo_col_sbinfo fills in the column's sbspace before ifx_lo_create sees it.
constexpr std::array<std::uint8_t, 596> kSmartLobSpecTemplate = {
    0xda, 0xda, 0xfe, 0xed, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0xff, 0xff,
    0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
};

constexpr std::int32_t kLoOpenMode = 8;

// SQ_LODATA / LO_WRITE: u16 fd, u32 total, u16 buffer size, then u16-length
// chunks padded to even, then SQ_EOT. The reply is the opcode, LO_WRITE, the
// u32 byte count written, and SQ_EOT.
std::expected<void, Error> writeLoData(TcpSocket& sock, std::int32_t fd, std::span<const std::byte> content) {
    constexpr std::size_t kMaxChunk = 30000;

    ByteWriter req;
    req.u16(opcode::kLoData);
    req.u16(2); // LO_WRITE
    req.u16(static_cast<std::uint16_t>(fd));
    req.u32(static_cast<std::uint32_t>(content.size()));
    req.u16(32000);
    std::size_t offset = 0;
    while (offset < content.size()) {
        std::size_t chunkLen = std::min(kMaxChunk, content.size() - offset);
        req.u16(static_cast<std::uint16_t>(chunkLen));
        req.bytes(content.subspan(offset, chunkLen));
        if (chunkLen & 1) req.u8(0);
        offset += chunkLen;
    }
    req.u16(opcode::kEot);
    if (auto r = sock.writeAll(req.view()); !r) return std::unexpected(r.error());

    auto tag = readU16(sock);
    if (!tag) return std::unexpected(tag.error());
    if (*tag == opcode::kError) {
        auto err = readErrorRecord(sock);
        if (!err) return std::unexpected(err.error());
        return std::unexpected(*err);
    }
    if (*tag != opcode::kLoData) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_LODATA (LO_WRITE)"});
    }
    auto optype = readU16(sock);
    if (!optype) return std::unexpected(optype.error());
    if (*optype != 2) {
        return std::unexpected(Error{ErrorKind::Protocol, "unexpected SQ_LODATA optype in LO_WRITE reply"});
    }
    auto bytesWritten = readU32(sock);
    if (!bytesWritten) return std::unexpected(bytesWritten.error());
    if (*bytesWritten != content.size()) {
        return std::unexpected(Error{ErrorKind::Protocol, "SQ_LODATA LO_WRITE wrote " + std::to_string(*bytesWritten) +
                                                              " bytes, expected " + std::to_string(content.size())});
    }
    auto eot = readU16(sock);
    if (!eot) return std::unexpected(eot.error());
    if (*eot != opcode::kEot) {
        return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_LODATA LO_WRITE reply"});
    }
    return {};
}

} // namespace

std::expected<std::vector<std::byte>, Error> SqliConnection::fetchSmartLob(std::span<const std::byte> locatorPayload) {
    auto openHandle = getRoutineHandle(sock_, "function informix.ifx_lo_open(blob ,integer)");
    if (!openHandle) return std::unexpected(openHandle.error());

    ByteWriter openParams;
    appendFastPathLocatorParam(openParams, locatorPayload);
    appendFastPathIntParam(openParams, kLoOpenMode);
    if (auto r = sendExfpRoutine(sock_, openHandle->first, openHandle->second, openParams.view(), 2); !r) {
        return std::unexpected(r.error());
    }
    auto fd = receiveFpRoutineIntReturn(sock_);
    if (!fd) return std::unexpected(fd.error());

    // SQ_LODATA / LO_READ. The descriptor goes out as a smallint. The requested
    // size is only an upper bound; the reply states the real total.
    ByteWriter loReq;
    loReq.u16(opcode::kLoData);
    loReq.u16(0); // LO_READ
    loReq.u16(static_cast<std::uint16_t>(*fd));
    loReq.u32(0x7FFFFFFF);
    loReq.u16(32000);
    loReq.u16(opcode::kEot);
    if (auto r = sock_.writeAll(loReq.view()); !r) return std::unexpected(r.error());

    std::vector<std::byte> content;
    {
        auto tag = readU16(sock_);
        if (!tag) return std::unexpected(tag.error());
        if (*tag != opcode::kLoData) {
            return std::unexpected(Error{ErrorKind::Protocol, "unexpected reply tag to SQ_LODATA"});
        }
        if (!readU16(sock_)) return std::unexpected(Error{ErrorKind::Transport, "read failed (lodata optype)"});
        auto fileSizeR = readU32(sock_);
        if (!fileSizeR) return std::unexpected(fileSizeR.error());
        auto fileSize = static_cast<std::int32_t>(*fileSizeR);
        if (fileSize < 0) {
            return std::unexpected(Error{ErrorKind::Server, "SQ_LODATA reported a negative size (isamcode " +
                                                                std::to_string(fileSize) + ")"});
        }
        // No terminator chunk: read until the announced total is consumed.
        std::int64_t remaining = fileSize;
        while (remaining > 0) {
            auto chunkLen = readU16(sock_);
            if (!chunkLen) return std::unexpected(chunkLen.error());
            auto chunk = sock_.readExactN(*chunkLen);
            if (!chunk) return std::unexpected(chunk.error());
            content.insert(content.end(), chunk->begin(), chunk->end());
            if (*chunkLen & 1) {
                auto pad = sock_.readExactN(1);
                if (!pad) return std::unexpected(pad.error());
            }
            remaining -= *chunkLen;
        }

        auto eot = readU16(sock_);
        if (!eot) return std::unexpected(eot.error());
        if (*eot != opcode::kEot) {
            return std::unexpected(Error{ErrorKind::Protocol, "missing SQ_EOT after SQ_LODATA reply"});
        }
    }

    auto closeHandle = getRoutineHandle(sock_, "function informix.ifx_lo_close(integer)");
    if (!closeHandle) return std::unexpected(closeHandle.error());
    ByteWriter closeParams;
    appendFastPathIntParam(closeParams, *fd);
    if (auto r = sendExfpRoutine(sock_, closeHandle->first, closeHandle->second, closeParams.view(), 1); !r) {
        return std::unexpected(r.error());
    }
    auto closeStatus = receiveFpRoutineIntReturn(sock_);
    if (!closeStatus) return std::unexpected(closeStatus.error());

    return content;
}

std::expected<std::vector<std::byte>, Error> SqliConnection::createSmartLob(std::string_view tableDotColumn,
                                                                            std::span<const std::byte> content) {
    auto sbinfoHandle = getRoutineHandle(sock_, "function informix.ifx_lo_col_sbinfo(lvarchar,ifx_lo_spec)");
    if (!sbinfoHandle) return std::unexpected(sbinfoHandle.error());

    ByteWriter sbinfoParams;
    appendFastPathLvarcharParam(sbinfoParams, tableDotColumn);
    appendFastPathExtendedParam(sbinfoParams, ifxtype::kUdt, "ifx_lo_spec",
                                std::as_bytes(std::span(kSmartLobSpecTemplate)));
    if (auto r = sendExfpRoutine(sock_, sbinfoHandle->first, sbinfoHandle->second, sbinfoParams.view(), 2); !r) {
        return std::unexpected(r.error());
    }
    auto sbinfoResult = receiveExtendedPlusIntReply(sock_);
    if (!sbinfoResult) return std::unexpected(sbinfoResult.error());
    auto& resolvedSpec = sbinfoResult->first;

    // ifx_lo_create's third argument is a blank locator that only satisfies
    // the signature.
    auto createHandle = getRoutineHandle(sock_, "function informix.ifx_lo_create( ifx_lo_spec,integer,blob)");
    if (!createHandle) return std::unexpected(createHandle.error());

    ByteWriter createParams;
    appendFastPathExtendedParam(createParams, ifxtype::kUdt, "ifx_lo_spec", resolvedSpec);
    appendFastPathIntParam(createParams, kLoOpenMode);
    std::array<std::byte, 72> blankLocator{};
    appendFastPathExtendedParam(createParams, ifxtype::kUdt, "blob", blankLocator);
    if (auto r = sendExfpRoutine(sock_, createHandle->first, createHandle->second, createParams.view(), 3); !r) {
        return std::unexpected(r.error());
    }
    auto created = receiveExtendedPlusIntReply(sock_);
    if (!created) return std::unexpected(created.error());
    auto& [newLocator, fd] = *created;

    if (auto r = writeLoData(sock_, fd, content); !r) return std::unexpected(r.error());

    auto closeHandle = getRoutineHandle(sock_, "function informix.ifx_lo_close(integer)");
    if (!closeHandle) return std::unexpected(closeHandle.error());
    ByteWriter closeParams;
    appendFastPathIntParam(closeParams, fd);
    if (auto r = sendExfpRoutine(sock_, closeHandle->first, closeHandle->second, closeParams.view(), 1); !r) {
        return std::unexpected(r.error());
    }
    auto closeStatus = receiveFpRoutineIntReturn(sock_);
    if (!closeStatus) return std::unexpected(closeStatus.error());

    return newLocator;
}

namespace {

std::expected<void, Error> sendBareOpcodeAndReadReply(TcpSocket& sock, std::uint16_t op,
                                                      std::optional<std::uint16_t> extraField = std::nullopt) {
    ByteWriter w;
    w.u16(op);
    if (extraField) w.u16(*extraField);
    w.u16(kSqEot);
    if (auto r = sock.writeAll(w.view()); !r) return r;

    return readSimpleReply(sock);
}

} // namespace

std::expected<void, Error> SqliConnection::beginTransaction() {
    return sendBareOpcodeAndReadReply(sock_, opcode::kBegin);
}

std::expected<void, Error> SqliConnection::commitTransaction() {
    return sendBareOpcodeAndReadReply(sock_, opcode::kCommitWork);
}

std::expected<void, Error> SqliConnection::rollbackTransaction() {
    // SQ_RBWORK takes a savepoint id; 0 rolls back the whole transaction.
    return sendBareOpcodeAndReadReply(sock_, opcode::kRollbackWork, std::uint16_t{0});
}

std::expected<SqliConnection, Error> SqliConnection::connect(const std::string& host, int port,
                                                             const ConnectParams& params) {
    auto sock = TcpSocket::connect(host, port);
    if (!sock) return std::unexpected(sock.error());

    auto info = performHandshake(*sock, params);
    if (!info) return std::unexpected(info.error());

    auto caps = negotiateProtocols(*sock);
    if (!caps) return std::unexpected(caps.error());

    if (auto r = sendEnv(*sock); !r) return std::unexpected(r.error());

    if (!params.database.empty()) {
        if (auto r = selectDatabase(*sock, params.database); !r) return std::unexpected(r.error());
    }

    return SqliConnection(std::move(*sock), std::move(*info), caps->has4ByteOffsets, caps->namedParametersSupported);
}

std::expected<void, Error> SqliConnection::disconnectOrderly() {
    ByteWriter w;
    w.u16(kSqExit);
    if (auto r = sock_.writeAll(w.view()); !r) return r;

    // The server either acknowledges SQ_EXIT or just closes the socket. Both
    // count as a clean disconnect.
    auto readU16 = [this]() -> std::expected<std::uint16_t, Error> {
        auto b = sock_.readExactN(2);
        if (!b) return std::unexpected(b.error());
        ByteReader r(*b);
        return r.u16();
    };

    auto last = readU16();
    while (last.has_value() && *last == kSqXactStat) {
        for (int i = 0; i < 3 && last.has_value(); ++i) (void)readU16();
        last = readU16();
    }

    sock_.close();
    return {};
}

} // namespace ifxsqli
