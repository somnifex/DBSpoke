add_library(ifx_sqli STATIC
  version.cpp
  transport.cpp
  handshake.cpp
  connection.cpp
  statement.cpp
  types.cpp
)

target_include_directories(ifx_sqli PUBLIC ${CMAKE_SOURCE_DIR})
target_compile_features(ifx_sqli PUBLIC cxx_std_26)
target_compile_definitions(ifx_sqli PRIVATE
  IFXODBC_VERSION_MAJOR=${PROJECT_VERSION_MAJOR}
  IFXODBC_VERSION_MINOR=${PROJECT_VERSION_MINOR}
  IFXODBC_VERSION_PATCH=${PROJECT_VERSION_PATCH})

if(WIN32)
  target_link_libraries(ifx_sqli PUBLIC ws2_32)
else()
  # TLS is Linux-only; on Windows, asking for it returns an error.
  find_package(OpenSSL REQUIRED)
  target_link_libraries(ifx_sqli PUBLIC OpenSSL::SSL)
endif()
