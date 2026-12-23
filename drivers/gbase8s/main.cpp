#include "nlohmann/json.hpp"
#include "sqli/statement.h"
#include "sqli/types.h"

#include <algorithm>
#include <charconv>
#include <cctype>
#include <chrono>
#include <cmath>
#include <iostream>
#include <limits>
#include <stdexcept>

using nlohmann::json;
namespace sql = ifxsqli;
using namespace sql::ifxtype;

namespace {
struct RequestError : std::runtime_error {
    using std::runtime_error::runtime_error;
};

template <typename T>
T checked(std::expected<T, sql::Error> result) {
    if (!result) throw result.error();
    return std::move(*result);
}

void checked(std::expected<void, sql::Error> result) {
    if (!result) throw result.error();
}

json cell(const char* type, const std::string& value) {
    return {{"type", type}, {"value", value}};
}

json null_cell() {
    return {{"type", "null"}};
}

template <typename T>
json number(const char* type, std::optional<T> value) {
    if (!value) return null_cell();
    char buffer[128];
    const auto [end, error] = std::to_chars(buffer, buffer + sizeof(buffer), *value);
    if (error != std::errc{}) throw RequestError("FORMAT");
    return cell(type, std::string(buffer, end));
}

json text(const char* type, std::optional<std::string> value) {
    return value ? cell(type, *value) : null_cell();
}

std::string hex(std::span<const std::byte> raw) {
    constexpr std::string_view digits = "0123456789abcdef";
    std::string value;
    value.reserve(2 * raw.size());
    for (auto byte : raw) {
        const auto n = std::to_integer<unsigned>(byte);
        value.push_back(digits[n >> 4]);
        value.push_back(digits[n & 15]);
    }
    return value;
}

json decode(sql::SqliConnection& connection, const sql::ColumnDesc& col, std::span<const std::byte> raw) {
    switch (col.ifxType) {
        case kChar: return text("text", checked(sql::decodeChar(raw)));
        case kVarchar:
        case kNVarchar:
            if (raw.size() == 3 && raw[2] == std::byte{0}) return null_cell();
            return cell("text", std::string(reinterpret_cast<const char*>(raw.data() + 2), raw.size() - 2));
        case kSmallInt: return number("integer", checked(sql::decodeSmallInt(raw)));
        case kInteger:
        case kSerial: return number("integer", checked(sql::decodeInteger(raw)));
        case kBigInt:
        case kBigSerial: return number("integer", checked(sql::decodeBigInt(raw)));
        case kSmallFloat: return number("real", checked(sql::decodeSmallFloat(raw)));
        case kFloat: return number("real", checked(sql::decodeFloat(raw)));
        case kDecimal: {
            const auto scale = col.encodedLength & 255;
            return text("decimal", checked(sql::decodeDecimal(raw, col.encodedLength >> 8, scale)));
        }
        case kDate: {
            const auto days = checked(sql::decodeDateUnixDays(raw));
            if (!days) return null_cell();
            using namespace std::chrono;
            const year_month_day date{sys_days{} + std::chrono::days(*days)};
            const auto pad = [](unsigned value, std::size_t width) {
                auto field = std::to_string(value);
                if (field.size() < width) field.insert(0, width - field.size(), '0');
                return field;
            };
            const auto year = static_cast<int>(date.year());
            if (year < 0) throw RequestError("FORMAT");
            return cell("text", pad(year, 4) + "-" + pad(unsigned(date.month()), 2) + "-" + pad(unsigned(date.day()), 2));
        }
        case kByte:
        case kText: {
            if (raw.empty() || raw[0] == std::byte{0x80}) return null_cell();
            const auto bytes = checked(connection.fetchSimpleLob(raw));
            if (col.ifxType == kByte) return cell("blob", hex(bytes));
            return cell("text", std::string(reinterpret_cast<const char*>(bytes.data()), bytes.size()));
        }
        default: throw RequestError("FORMAT");
    }
}

sql::BindParam bind(const json& value) {
    const auto type = value.at("type").get<std::string>();
    sql::BindParam parameter{};
    if (type == "null") {
        parameter.isNull = true;
        parameter.ifxType = kVarchar;
        return parameter;
    }
    const auto data = value.at("value").get<std::string>();
    if (type == "integer") {
        std::int64_t integer;
        const auto [end, error] = std::from_chars(data.data(), data.data() + data.size(), integer);
        if (error != std::errc{} || end != data.data() + data.size()) throw RequestError("PARAM");
        if (integer > std::numeric_limits<std::int32_t>::min() && integer <= std::numeric_limits<std::int32_t>::max()) {
            parameter.ifxType = kInteger;
            parameter.precisionField = sql::kIntegerBindPrecision;
            parameter.data = sql::encodeInteger(static_cast<std::int32_t>(integer));
        } else {
            parameter.ifxType = kBigInt;
            parameter.precisionField = sql::kBigIntBindPrecision;
            parameter.data = sql::encodeBigInt(integer);
        }
    } else if (type == "real") {
        double real;
        const auto [end, error] = std::from_chars(data.data(), data.data() + data.size(), real);
        if (error != std::errc{} || end != data.data() + data.size() || !std::isfinite(real)) throw RequestError("PARAM");
        parameter.ifxType = kFloat;
        parameter.precisionField = sql::kFloatBindPrecision;
        parameter.data = sql::encodeFloat(real);
    } else if (type == "decimal") {
        auto encoded = checked(sql::encodeDecimal(data));
        parameter.ifxType = kDecimal;
        parameter.precisionField = encoded.scale;
        parameter.data = std::move(encoded.data);
    } else if (type == "text" && data.size() <= std::numeric_limits<std::uint16_t>::max() && data.find('\0') == std::string::npos) {
        parameter.ifxType = kVarchar;
        parameter.precisionField = static_cast<std::uint16_t>(data.size());
        parameter.data = sql::encodeChar(data);
    } else {
        throw RequestError("PARAM");
    }
    return parameter;
}

json reply(bool active, const std::string& code = {}, bool lost = false) {
    return {{"code", code}, {"lost", lost}, {"transaction", active ? 1 : 0}, {"truncated", false}, {"results", json::array()}};
}

void send(const json& response) {
    std::cout << response.dump() << std::endl;
}

json execute(sql::SqliConnection& connection, const json& request, bool& active) {
    const auto statement = request.at("sql").get<std::string>();
    if (statement.size() > std::numeric_limits<std::uint16_t>::max()) throw RequestError("SQLSIZE");
    auto command = statement;
    command.erase(0, command.find_first_not_of(" \t\r\n"));
    if (const auto end = command.find_last_not_of(" \t\r\n;"); end != std::string::npos) command.erase(end + 1);
    std::transform(command.begin(), command.end(), command.begin(), [](unsigned char ch) { return std::toupper(ch); });
    std::vector<sql::BindParam> params;
    for (const auto& parameter : request.at("params")) params.push_back(bind(parameter));
    if (params.empty() && (command == "BEGIN" || command == "BEGIN WORK")) {
        checked(connection.beginTransaction());
        active = true;
        return reply(active);
    }
    if (params.empty() && (command == "COMMIT" || command == "COMMIT WORK")) {
        checked(connection.commitTransaction());
        active = false;
        return reply(active);
    }
    if (params.empty() && (command == "ROLLBACK" || command == "ROLLBACK WORK")) {
        checked(connection.rollbackTransaction());
        active = false;
        return reply(active);
    }
    const auto limit = request.at("limit").get<std::size_t>();
    const auto batchRows = request.value("batch_rows", std::size_t{0});
    auto bytes = request.at("bytes").get<std::size_t>();
    auto query = checked(sql::SqliStatement::prepare(connection, statement));
    if (params.size() != query.paramCount()) {
        checked(query.release());
        throw RequestError("PARAM");
    }
    try {
        checked(query.execute(params));
    } catch (const sql::Error& error) {
        if (error.kind == sql::ErrorKind::Server) checked(query.release());
        throw;
    }
    auto result = reply(active);
    auto rows = json::array();
    auto columns = json::array();
    auto affected = json(nullptr);
    bool truncated = false;
    if (query.hasResultSet()) {
        for (const auto& column : query.columns()) columns.push_back(column.name);
        std::size_t received = 0;
        try {
            while (auto row = checked(query.fetchRow())) {
                if (received == limit) {
                    truncated = true;
                    break;
                }
                auto values = json::array();
                for (std::size_t i = 0; i < row->size(); ++i) {
                    values.push_back(decode(connection, query.columns()[i], row->at(i)));
                }
                const auto size = values.dump().size();
                if (size > bytes) {
                    truncated = true;
                    break;
                }
                bytes -= size;
                rows.push_back(std::move(values));
                ++received;
                if (rows.size() == batchRows) {
                    auto preview = reply(active);
                    preview["batch"] = 0;
                    preview["results"].push_back({{"columns", columns}, {"rows", std::move(rows)}, {"truncated", false}});
                    send(preview);
                    rows = json::array();
                }
            }
        } catch (const RequestError&) {
            checked(query.close());
            checked(query.release());
            throw;
        }
        checked(query.close());
    } else {
        affected = query.rowCount();
    }
    checked(query.release());
    result["results"].push_back({{"columns", columns}, {"rows", std::move(rows)}, {"affected", affected}, {"truncated", truncated}});
    return result;
}

} // namespace

int main() {
    bool active = false;
    std::string line;
    if (!std::getline(std::cin, line)) return 1;
    try {
        auto config = json::parse(line);
        if (config.at("tls").get<bool>()) throw RequestError("CONNECT");
        sql::ConnectParams params{
            config.at("user").get<std::string>(), config.at("password").get<std::string>(),
            config.at("serverName").get<std::string>(), config.at("database").get<std::string>(), "DBSpoke"};
        auto connection = checked(sql::SqliConnection::connect(config.at("host").get<std::string>(), config.at("port").get<int>(), params));
        if (!connection.serverInfo().serverVersion.starts_with("GBase Server Version")) throw RequestError("CONNECT");
        send(reply(active));
        while (std::getline(std::cin, line)) {
            try {
                send(execute(connection, json::parse(line), active));
            } catch (const RequestError& error) {
                send(reply(active, error.what()));
            } catch (const sql::Error& error) {
                if (error.kind != sql::ErrorKind::Server) {
                    send(reply(active, "", true));
                    return 1;
                }
                send(reply(active, "GBSQL"));
            }
        }
    } catch (const std::exception&) {
        send(reply(active, "CONNECT"));
        return 1;
    } catch (const sql::Error&) {
        send(reply(active, "CONNECT"));
        return 1;
    }
}
