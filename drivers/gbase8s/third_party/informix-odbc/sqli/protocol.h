#pragma once

#include <cstdint>

namespace ifxsqli::opcode {

/// SQLI tagged-record opcodes used by this driver.
inline constexpr std::uint16_t kCommand = 1;
inline constexpr std::uint16_t kPrepare = 2;
inline constexpr std::uint16_t kCursorName = 3;
inline constexpr std::uint16_t kId = 4;
inline constexpr std::uint16_t kBind = 5;
inline constexpr std::uint16_t kOpen = 6;
inline constexpr std::uint16_t kExecute = 7;
inline constexpr std::uint16_t kDescribe = 8;
inline constexpr std::uint16_t kFetch = 9;
inline constexpr std::uint16_t kClose = 10;
inline constexpr std::uint16_t kRelease = 11;
inline constexpr std::uint16_t kEot = 12;
inline constexpr std::uint16_t kError = 13;
inline constexpr std::uint16_t kTuple = 14;
inline constexpr std::uint16_t kDone = 15;
inline constexpr std::uint16_t kCommitWork = 19;
inline constexpr std::uint16_t kRollbackWork = 20;
inline constexpr std::uint16_t kNonCursorDescribe = 22;
inline constexpr std::uint16_t kBegin = 35;

/// Simple LOB transfer. kFetchBlob carries a 56-byte descriptor; kBlob
/// carries data chunks in either direction (an upload ends with an empty
/// chunk); kFerr replaces the final chunk if an upload's source fails.
inline constexpr std::uint16_t kFetchBlob = 38;
inline constexpr std::uint16_t kBlob = 39;
inline constexpr std::uint16_t kFerr = 40;
/// Header before the upload chunk streams: u16 count of non-NULL BYTE/TEXT
/// parameters. Without it the server answers SQ_EXIT and drops the session.
inline constexpr std::uint16_t kBBind = 41;

inline constexpr std::uint16_t kWantDone = 49;
inline constexpr std::uint16_t kCost = 55;
inline constexpr std::uint16_t kExit = 56;
inline constexpr std::uint16_t kInsertDone = 94;

/// Fastpath RPC, used to call built-in routines such as ifx_lo_open.
/// kGetRoutine resolves a signature to a handle; kExfpRoutine invokes it
/// with an embedded SQ_BIND block; kFpRoutine is the reply carrying return
/// values; kLoData reads/writes an open smart-LOB descriptor. Requests and
/// replies are all SQ_EOT-terminated.
inline constexpr std::uint16_t kLoData = 97;
inline constexpr std::uint16_t kReturnType = 100;
inline constexpr std::uint16_t kGetRoutine = 101;
inline constexpr std::uint16_t kExfpRoutine = 102;
inline constexpr std::uint16_t kFpRoutine = 103;

inline constexpr std::uint16_t kProtocols = 126;

} // namespace ifxsqli::opcode
