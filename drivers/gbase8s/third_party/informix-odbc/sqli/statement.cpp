#include "sqli/statement.h"

#include "sqli/byte_io.h"
#include "sqli/protocol.h"
#include "sqli/types.h"

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <span>
#include <string_view>

namespace ifxsqli {

namespace {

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

// Splits a TUPLE payload into per-column slices. An unknown type is an error
// rather than a guess, because one wrong width misaligns every later column.
std::expected<std::vector<std::vector<std::byte>>, Error> splitRow(std::span<const std::byte> row,
                                                                   const std::vector<ColumnDesc>& columns, bool gbaseWideVarchar) {
    std::vector<std::vector<std::byte>> result;
    result.reserve(columns.size());
    std::size_t offset = 0;
    for (const auto& col : columns) {
        std::size_t width = 0;
        switch (col.ifxType) {
            case ifxtype::kChar:
            case ifxtype::kByte:
            case ifxtype::kText: width = col.encodedLength; break;
            case ifxtype::kBoolean: {
                // BLOB/CLOB: null flag, u32 length, then the 72-byte locator (length 0
                // and no payload when NULL).
                if (col.extendedTypeName == "blob" || col.extendedTypeName == "clob") {
                    if (offset + 5 > row.size()) {
                        return std::unexpected(
                            Error{ErrorKind::Protocol, "row truncated reading smart LOB null flag/length"});
                    }
                    bool isNull = row[offset] == std::byte{1};
                    ByteReader lenReader(std::span<const std::byte>(row).subspan(offset + 1, 4));
                    std::uint32_t length = lenReader.u32();
                    width = isNull ? 5 : 5 + static_cast<std::size_t>(length);
                    break;
                }
                // See decodeBoolean.
                if (offset >= row.size()) {
                    return std::unexpected(Error{ErrorKind::Protocol, "row truncated reading boolean null flag"});
                }
                width = (row[offset] == std::byte{1}) ? 5 : 6;
                break;
            }
            case ifxtype::kSmallInt: width = 2; break;
            case ifxtype::kInteger:
            case ifxtype::kSerial:
            case ifxtype::kDate:
            case ifxtype::kSmallFloat: width = 4; break;
            case ifxtype::kBigInt:
            case ifxtype::kBigSerial:
            case ifxtype::kFloat: width = 8; break;
            case ifxtype::kVarchar:
            case ifxtype::kNVarchar: {
                if (gbaseWideVarchar) {
                    if (row.size() - offset < 2) return std::unexpected(Error{ErrorKind::Protocol, "truncated GBase VARCHAR"});
                    ByteReader reader(row.subspan(offset, 2));
                    const auto size = reader.u16();
                    width = 2 + size;
                    break;
                }
                if (offset >= row.size()) {
                    return std::unexpected(Error{ErrorKind::Protocol, "row truncated reading varchar length byte"});
                }
                width = 1 + static_cast<std::size_t>(std::to_integer<unsigned char>(row[offset]));
                break;
            }
            case ifxtype::kDecimal: { // 1 exponent byte + ceil(precision/2) mantissa bytes
                unsigned precision = (col.encodedLength >> 8) & 0xFF;
                width = 1 + (precision + 1) / 2;
                break;
            }
            case ifxtype::kDatetime: { // 1 exponent byte + ceil(totalDigits/2) mantissa bytes
                unsigned totalDigits = (col.encodedLength >> 8) & 0xFF;
                width = 1 + (totalDigits + 1) / 2;
                break;
            }
            case ifxtype::kInterval: {
                // The leading field and FRACTION each round up to whole digit pairs
                // independently, so ceil(totalDigits / 2) can come out one byte short.
                unsigned totalDigits = (col.encodedLength >> 8) & 0xFF;
                unsigned qualifierByte = col.encodedLength & 0xFF;
                unsigned start = (qualifierByte >> 4) & 0xF;
                unsigned end = qualifierByte & 0xF;
                unsigned wholeEnd = std::min(end, 10u);
                unsigned fractionDigits = end > 10 ? end - 10 : 0;
                unsigned leadingWidth = totalDigits - (wholeEnd - start) - fractionDigits;
                unsigned leadingPairBytes = (leadingWidth + 1) / 2;
                unsigned wholeFieldCount = (wholeEnd - start) / 2;
                unsigned fractionPairBytes = (fractionDigits + 1) / 2;
                width = 1 + leadingPairBytes + wholeFieldCount + fractionPairBytes;
                break;
            }
            default:
                return std::unexpected(
                    Error{ErrorKind::Protocol, "unsupported column type " + std::to_string(col.ifxType)});
        }
        if (offset + width > row.size()) {
            return std::unexpected(Error{ErrorKind::Protocol, "row data shorter than column layout implies"});
        }
        result.emplace_back(row.begin() + static_cast<std::ptrdiff_t>(offset),
                            row.begin() + static_cast<std::ptrdiff_t>(offset + width));
        offset += width;
    }
    return result;
}

// SQ_BIND layout: u16 opcode, u16 count, then for each parameter u16 type,
// [owner, name for extended types], u16 indicator (-1 = NULL), u16 precision,
// and the value bytes padded to even length (omitted for NULL). The precision
// field is sent for NULLs too; leaving it out hangs the server whenever the
// NULL isn't the last parameter.
void writeBindBlock(ByteWriter& w, const std::vector<BindParam>& params) {
    w.u16(opcode::kBind);
    w.u16(static_cast<std::uint16_t>(params.size()));
    for (const auto& p : params) {
        w.u16(static_cast<std::uint16_t>(p.ifxType));
        if (p.extendedOwnerName && p.extendedTypeName) {
            w.ifxChar2(*p.extendedOwnerName);
            w.ifxChar2(*p.extendedTypeName);
        }
        if (p.isNull) {
            w.u16(static_cast<std::uint16_t>(-1));
            w.u16(0);
            continue;
        }
        w.u16(0);
        w.u16(p.precisionField);
        w.bytes(p.data);
        if (p.data.size() & 1) w.u8(0);
    }

    // BYTE/TEXT content follows the bind block: SQ_BBIND with the count of
    // non-NULL LOB parameters, then for each one SQ_BLOB chunks of at most 1 KB
    // ending in an empty chunk. NULL LOB parameters get no stream.
    std::size_t blobCount = 0;
    for (const auto& p : params) {
        if (!p.isNull && (p.ifxType == ifxtype::kByte || p.ifxType == ifxtype::kText)) ++blobCount;
    }
    if (blobCount > 0) {
        w.u16(opcode::kBBind);
        w.u16(static_cast<std::uint16_t>(blobCount));
        constexpr std::size_t kMaxChunkSize = 1024;
        for (const auto& p : params) {
            if (p.isNull || (p.ifxType != ifxtype::kByte && p.ifxType != ifxtype::kText)) continue;
            if (p.simpleLobContent) {
                const auto& content = *p.simpleLobContent;
                std::size_t offset = 0;
                while (offset < content.size()) {
                    std::size_t chunkLen = std::min(kMaxChunkSize, content.size() - offset);
                    w.u16(opcode::kBlob);
                    w.u16(static_cast<std::uint16_t>(chunkLen));
                    w.bytes(std::span<const std::byte>(content).subspan(offset, chunkLen));
                    if (chunkLen & 1) w.u8(0);
                    offset += chunkLen;
                }
            }
            w.u16(opcode::kBlob);
            w.u16(0);
        }
    }
}

} // namespace

std::size_t countParamMarkers(std::string_view sql) {
    std::size_t count = 0;
    for (std::size_t i = 0; i < sql.size(); ++i) {
        char c = sql[i];
        if (c == '\'' || c == '"') {
            auto close = sql.find(c, i + 1);
            if (close == std::string_view::npos) break;
            i = close;
        } else if (c == '-' && i + 1 < sql.size() && sql[i + 1] == '-') {
            auto eol = sql.find('\n', i);
            if (eol == std::string_view::npos) break;
            i = eol;
        } else if (c == '{') {
            auto close = sql.find('}', i + 1);
            if (close == std::string_view::npos) break;
            i = close;
        } else if (c == '/' && i + 1 < sql.size() && sql[i + 1] == '*') {
            auto close = sql.find("*/", i + 2);
            if (close == std::string_view::npos) break;
            i = close + 1;
        } else if (c == '?') {
            ++count;
        }
    }
    return count;
}

std::expected<SqliStatement, Error> SqliStatement::prepare(SqliConnection& conn, const std::string& sql) {
    SqliStatement stmt(conn);
    stmt.paramCount_ = countParamMarkers(sql);
    auto& sock = conn.transport();

    ByteWriter w;
    w.u16(opcode::kPrepare);
    // numqmarks is u16 count + u16 reserved on wide connections, a single u16
    // otherwise.
    w.u16(static_cast<std::uint16_t>(stmt.paramCount_));
    if (conn.has4ByteOffsets()) w.u16(0);
    w.ifxChar2(sql);
    w.u16(opcode::kNonCursorDescribe);
    w.u16(opcode::kWantDone);
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto batch = stmt.processResponseBatch();
    if (!batch) return std::unexpected(batch.error());

    return stmt;
}

std::expected<void, Error> SqliStatement::execute(const std::vector<BindParam>& params) {
    auto& sock = conn_->transport();

    if (!hasResultSet()) {
        // Anything but a SELECT executes directly; opening a cursor on it fails.
        ByteWriter w;
        w.u16(opcode::kId);
        w.u16(statementId_);
        if (!params.empty()) writeBindBlock(w, params);
        w.u16(opcode::kExecute);
        w.u16(opcode::kEot);
        if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

        auto batch = processResponseBatch();
        if (!batch) return std::unexpected(batch.error());

        cursorOpen_ = false;
        return {};
    }

    static std::atomic<std::uint64_t> counter{1};
    std::uint64_t n = counter.fetch_add(1);
    char buf[24];
    std::snprintf(buf, sizeof(buf), "_odbc%013llu", static_cast<unsigned long long>(n));
    cursorName_ = buf;

    ByteWriter w;
    w.u16(opcode::kId);
    w.u16(statementId_);
    if (!params.empty()) writeBindBlock(w, params);
    w.u16(opcode::kCursorName);
    w.ifxChar2(cursorName_);
    w.u16(opcode::kOpen);
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto batch = processResponseBatch();
    if (!batch) return std::unexpected(batch.error());

    cursorOpen_ = true;
    typeSent_ = false;
    exhausted_ = false;
    pendingRows_.clear();
    return {};
}

std::expected<void, Error> SqliStatement::fetchNextBatch() {
    auto& sock = conn_->transport();
    ByteWriter w;
    w.u16(opcode::kId);
    w.u16(statementId_);
    if (!typeSent_) {
        // SQ_RETURN_TYPE tells the server how to render each column, and is
        // required whenever variable-length columns are present. Extended types are
        // sent as a remapped code plus the owner/name pair DESCRIBE reported;
        // without that, the server drops the connection.
        w.u16(opcode::kReturnType);
        w.u16(1); // direction: 1 = fetch
        w.u16(static_cast<std::uint16_t>(columns_.size()));
        for (const auto& col : columns_) {
            bool extended =
                col.extendedId != 0 && col.ifxType != ifxtype::kVarchar && col.ifxType != ifxtype::kNVarchar;
            if (extended) {
                std::uint16_t remapped;
                switch (col.extendedId) {
                    case 1: remapped = 43; break;
                    case 3: remapped = 46; break;
                    case 4: remapped = 47; break;
                    case 5: remapped = 45; break;
                    default: remapped = 44; break;
                }
                w.u16(remapped);
                w.ifxChar2(col.extendedOwnerName);
                w.ifxChar2(col.extendedTypeName);
            } else {
                w.u16(static_cast<std::uint16_t>(col.ifxType));
            }
            w.u32(col.encodedLength);
        }
        typeSent_ = true;
    }
    w.u16(opcode::kFetch);
    // Fetch buffer size is u32 plus a u16 fetch-array size on wide
    // connections, a single u16 otherwise.
    if (conn_->has4ByteOffsets()) {
        w.u32(4096);
        w.u16(0);
    } else {
        w.u16(4096);
    }
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto sawTuple = processResponseBatch();
    if (!sawTuple) return std::unexpected(sawTuple.error());
    if (!*sawTuple) exhausted_ = true;
    return {};
}

std::expected<std::optional<std::vector<std::vector<std::byte>>>, Error> SqliStatement::fetchRow() {
    if (pendingRows_.empty()) {
        if (exhausted_) return std::optional<std::vector<std::vector<std::byte>>>{};
        if (auto r = fetchNextBatch(); !r) return std::unexpected(r.error());
        if (pendingRows_.empty()) return std::optional<std::vector<std::vector<std::byte>>>{};
    }
    auto row = std::move(pendingRows_.front());
    pendingRows_.pop_front();
    return std::optional(std::move(row));
}

std::expected<void, Error> SqliStatement::close() {
    if (!cursorOpen_) return {};

    auto& sock = conn_->transport();
    ByteWriter w;
    w.u16(opcode::kId);
    w.u16(statementId_);
    w.u16(opcode::kClose);
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto batch = processResponseBatch();
    if (!batch) return std::unexpected(batch.error());
    cursorOpen_ = false;
    return {};
}

std::expected<void, Error> SqliStatement::release() {
    auto& sock = conn_->transport();
    ByteWriter w;
    w.u16(opcode::kId);
    w.u16(statementId_);
    w.u16(opcode::kRelease);
    w.u16(opcode::kEot);
    if (auto r = sock.writeAll(w.view()); !r) return std::unexpected(r.error());

    auto batch = processResponseBatch();
    if (!batch) return std::unexpected(batch.error());
    return {};
}

// Drains one response up to SQ_EOT. Returns whether any TUPLE arrived.
std::expected<bool, Error> SqliStatement::processResponseBatch() {
    auto& sock = conn_->transport();
    const bool wide = conn_->has4ByteOffsets();
    std::optional<Error> pendingError;
    bool sawTuple = false;

    for (;;) {
        auto tag = readU16(sock);
        if (!tag) return std::unexpected(tag.error());
        if (*tag == opcode::kEot) break;

        switch (*tag) {
            case opcode::kDescribe: {
                auto stype = readU16(sock);
                if (!stype) return std::unexpected(stype.error());
                statementType_ = *stype;

                auto sid = readU16(sock);
                if (!sid) return std::unexpected(sid.error());
                statementId_ = *sid;

                if (auto estCost = readU32(sock); !estCost) return std::unexpected(estCost.error());       // unused
                if (auto tupleSize = readU16(sock); !tupleSize) return std::unexpected(tupleSize.error()); // unused

                auto nfields = readU16(sock);
                if (!nfields) return std::unexpected(nfields.error());

                std::uint32_t stringTableSize;
                if (wide) {
                    auto v = readU32(sock);
                    if (!v) return std::unexpected(v.error());
                    stringTableSize = *v;
                } else {
                    auto v = readU16(sock);
                    if (!v) return std::unexpected(v.error());
                    stringTableSize = *v;
                }

                columns_.clear();
                columns_.resize(*nfields);
                for (std::uint16_t i = 0; i < *nfields; ++i) {
                    if (wide) {
                        if (!readU32(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (field index)"});
                    } else {
                        if (!readU16(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (field index)"});
                    }
                    if (wide) {
                        if (!readU32(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (column start)"});
                    } else {
                        if (!readU16(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (column start)"});
                    }

                    auto colType = readU16(sock);
                    if (!colType) return std::unexpected(colType.error());
                    columns_[i].ifxType = *colType & 0xFF;
                    columns_[i].notNull = (*colType & 0x100) != 0;

                    if (wide) {
                        auto extId = readU32(sock);
                        if (!extId) return std::unexpected(Error{ErrorKind::Transport, "read failed (extended id)"});
                        columns_[i].extendedId = *extId;
                        auto owner = readIfxChar2(sock);
                        if (!owner) return std::unexpected(owner.error());
                        columns_[i].extendedOwnerName = *owner;
                        auto extName = readIfxChar2(sock);
                        if (!extName) return std::unexpected(extName.error());
                        columns_[i].extendedTypeName = *extName;
                        if (!readU16(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (reference)"});
                        if (!readU16(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (alignment)"});
                        if (!readU32(sock))
                            return std::unexpected(Error{ErrorKind::Transport, "read failed (source type)"});

                        auto encLen = readU32(sock);
                        if (!encLen) return std::unexpected(encLen.error());
                        columns_[i].encodedLength = *encLen;
                    } else {
                        auto encLen = readU16(sock);
                        if (!encLen) return std::unexpected(encLen.error());
                        columns_[i].encodedLength = *encLen;
                    }
                }

                if (stringTableSize > 0) {
                    auto strtab = sock.readExactN(stringTableSize);
                    if (!strtab) return std::unexpected(strtab.error());
                    if (stringTableSize & 1) {
                        auto pad = sock.readExactN(1);
                        if (!pad) return std::unexpected(pad.error());
                    }
                    std::size_t start = 0;
                    for (std::uint16_t i = 0; i < *nfields && start < strtab->size(); ++i) {
                        std::size_t end = start;
                        while (end < strtab->size() && (*strtab)[end] != std::byte{0}) ++end;
                        columns_[i].name.assign(reinterpret_cast<const char*>(strtab->data() + start), end - start);
                        start = end + 1;
                    }
                }
                break;
            }
            case opcode::kDone: {
                if (!readU16(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (warnings)"});
                auto rowCount = readU32(sock);
                if (!rowCount) return std::unexpected(Error{ErrorKind::Transport, "read failed (row count)"});
                rowCount_ = *rowCount;
                if (!readU32(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (rowid)"});
                if (!readU32(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (serial id)"});
                break;
            }
            case opcode::kCost: {
                auto b = sock.readExactN(8);
                if (!b) return std::unexpected(b.error());
                break;
            }
            case opcode::kTuple: {
                if (!readU16(sock)) return std::unexpected(Error{ErrorKind::Transport, "read failed (tuple warning)"});
                std::uint32_t size;
                if (wide) {
                    auto v = readU32(sock);
                    if (!v) return std::unexpected(v.error());
                    size = *v;
                } else {
                    auto v = readU16(sock);
                    if (!v) return std::unexpected(v.error());
                    size = *v;
                }
                if (size > 0) {
                    auto raw = sock.readExactN(size);
                    if (!raw) return std::unexpected(raw.error());
                    if (size & 1) {
                        auto pad = sock.readExactN(1);
                        if (!pad) return std::unexpected(pad.error());
                    }
                    auto row = splitRow(*raw, columns_, conn_->serverInfo().serverVersion.starts_with("GBase Server Version"));
                    if (!row) return std::unexpected(row.error());
                    pendingRows_.push_back(std::move(*row));
                    sawTuple = true;
                }
                break;
            }
            case opcode::kInsertDone: {
                // 10-byte legacy serial8 followed by an 8-byte bigserial.
                auto serial8 = sock.readExactN(10);
                if (!serial8) return std::unexpected(serial8.error());
                lastSerialInserted_ = decodeLegacyLongInt(*serial8);

                auto bigSerial = sock.readExactN(8);
                if (!bigSerial) return std::unexpected(bigSerial.error());
                ByteReader r(*bigSerial);
                std::uint32_t hi = r.u32();
                std::uint32_t lo = r.u32();
                lastBigSerialInserted_ = static_cast<std::int64_t>((static_cast<std::uint64_t>(hi) << 32) | lo);
                break;
            }
            case opcode::kError: {
                auto sqlcodeRaw = readU16(sock);
                if (!sqlcodeRaw) return std::unexpected(sqlcodeRaw.error());
                auto sqlcode = static_cast<std::int16_t>(*sqlcodeRaw);

                if (sqlcode == -619) {
                    // -619 is a resync marker with a different trailer.
                    if (!readU16(sock) || !readU16(sock) || !readU16(sock)) {
                        return std::unexpected(Error{ErrorKind::Transport, "read failed (resync fields)"});
                    }
                    if (auto msg = readIfxChar2(sock); !msg) return std::unexpected(msg.error());
                    pendingError = Error{ErrorKind::Server, "server requested resync (sqlcode -619)"};
                    break;
                }

                auto isamcode = readU16(sock);
                if (!isamcode) return std::unexpected(isamcode.error());
                auto offset = readU32(sock);
                if (!offset) return std::unexpected(offset.error());

                std::string message;
                if (sqlcode != -368) {
                    auto msg = readIfxChar2(sock);
                    if (!msg) return std::unexpected(msg.error());
                    message = *msg;
                }
                pendingError = Error{ErrorKind::Server, "sqlcode " + std::to_string(sqlcode) + ": " + message};
                break;
            }
            default:
                return std::unexpected(
                    Error{ErrorKind::Protocol, "unrecognized statement-protocol tag " + std::to_string(*tag)});
        }
    }

    if (pendingError) return std::unexpected(*pendingError);
    return sawTuple;
}

} // namespace ifxsqli
