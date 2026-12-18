// Clang 23 resolves the float overloads in unary.cu through MSVC's host
// math declarations, leaving ptxas with an unresolved _ZL5roundf. Use
// libdevice directly for these two single-precision operations.
#include "ggml-cuda/unary.cuh"
#include "ggml-cuda/convert.cuh"
#ifdef __CUDA_ARCH__
#define round(x) __nv_roundf(x)
#define trunc(x) __nv_truncf(x)
#endif
#include "ggml-cuda/unary.cu"
