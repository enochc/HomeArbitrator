// Android only. Skia (Slint's renderer) is C++ and is linked against the
// NDK's static libc++. Built with newer libc++ headers, std::hash calls
// std::__hash_memory out of line, but the libc++ the app ends up linked
// with may not define it, and the app then crashes at launch with
// "cannot locate symbol _ZNSt6__ndk113__hash_memoryEPKvm".
//
// This supplies it as a weak symbol, so a libc++ that does define it wins.
// It uses libc++'s own hash, so results match the inline version.
#include <cstddef>
#include <functional>

// Skip it where the headers already define it inline (they do that when the
// target's libc++ lacks it), since a second definition would not compile.
#if !defined(_LIBCPP_AVAILABILITY_HAS_HASH_MEMORY) || _LIBCPP_AVAILABILITY_HAS_HASH_MEMORY
#  define ARB_DEFINE_HASH_MEMORY 1
#endif

#ifndef _LIBCPP_NOESCAPE
#  define _LIBCPP_NOESCAPE
#endif

#if ARB_DEFINE_HASH_MEMORY
_LIBCPP_BEGIN_NAMESPACE_STD

__attribute__((weak, visibility("default"))) size_t __hash_memory(_LIBCPP_NOESCAPE const void* ptr, size_t size) noexcept {
    return __murmur2_or_cityhash<size_t>()(ptr, size);
}

_LIBCPP_END_NAMESPACE_STD
#endif
