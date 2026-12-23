cmake_minimum_required(VERSION 3.20)
project(dbspoke_gbase8s VERSION 0.1.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(SQLI third_party/informix-odbc)
add_executable(dbspoke-gbase8s main.cpp
  ${SQLI}/sqli/connection.cpp
  ${SQLI}/sqli/handshake.cpp
  ${SQLI}/sqli/statement.cpp
  ${SQLI}/sqli/transport.cpp
  ${SQLI}/sqli/types.cpp)
target_include_directories(dbspoke-gbase8s PRIVATE ${SQLI} third_party)
if(MSVC)
  target_compile_options(dbspoke-gbase8s PRIVATE /utf-8)
  set_property(TARGET dbspoke-gbase8s PROPERTY MSVC_RUNTIME_LIBRARY MultiThreaded)
endif()
if(WIN32)
  target_compile_definitions(dbspoke-gbase8s PRIVATE NOMINMAX)
  target_link_libraries(dbspoke-gbase8s PRIVATE ws2_32)
  if(MINGW)
    target_link_options(dbspoke-gbase8s PRIVATE -static)
  endif()
else()
  target_compile_definitions(dbspoke-gbase8s PRIVATE DBSPOKE_SQLI_PLAINTEXT)
endif()
