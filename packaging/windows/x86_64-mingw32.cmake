# CMake toolchain file for cross-compiling Windows x86_64 (x86_64-pc-windows-gnu)
# dependencies (btls-sys / BoringSSL, libopus_sys) from Arch Linux via mingw-w64.
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR AMD64)

set(CMAKE_C_COMPILER /usr/bin/x86_64-w64-mingw32-gcc)
set(CMAKE_CXX_COMPILER /usr/bin/x86_64-w64-mingw32-g++)
set(CMAKE_ASM_COMPILER /usr/bin/x86_64-w64-mingw32-gcc)
set(CMAKE_RC_COMPILER /usr/bin/x86_64-w64-mingw32-windres)
set(CMAKE_AR /usr/bin/x86_64-w64-mingw32-ar)
set(CMAKE_RANLIB /usr/bin/x86_64-w64-mingw32-ranlib)
set(CMAKE_C_FLAGS_INIT "-march=znver5")
set(CMAKE_CXX_FLAGS_INIT "-march=znver5")
# Work around GCC 16 MinGW-w64 ICE in expand_one_stack_var_1 at -O0 with -march=znver5 (Win64 SEH + AVX locals).
set(CMAKE_C_FLAGS_DEBUG "-g -O2" CACHE STRING "" FORCE)
set(CMAKE_CXX_FLAGS_DEBUG "-g -O2" CACHE STRING "" FORCE)

set(CMAKE_FIND_ROOT_PATH /usr/x86_64-w64-mingw32)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)

# BoringSSL's Windows x86_64 assembly requires NASM (ASM_NASM), which is not
# installed on the Arch cross host; disable assembly in btls-sys.
set(OPENSSL_NO_ASM YES CACHE BOOL "" FORCE)
