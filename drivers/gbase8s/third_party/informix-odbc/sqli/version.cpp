#include "sqli/version.h"

namespace ifxsqli {

LibraryVersion version() noexcept {
    return LibraryVersion{IFXODBC_VERSION_MAJOR, IFXODBC_VERSION_MINOR, IFXODBC_VERSION_PATCH};
}

} // namespace ifxsqli
