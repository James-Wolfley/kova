// Without this list ggml dispatches on the physical GPU's capabilities,
// which may exceed those of the embedded cubin or JIT-compiled PTX.
#ifndef __CUDA_ARCH_LIST__
#error "Kova requires a CUDA compiler that defines __CUDA_ARCH_LIST__"
#endif

// CUDA 13.5's sm_61_intrinsics.hpp routes signed __dp4a through an NVCC
// builtin missing in Clang 23 and libdevice. ggml uses this for quantized
// dot products. Emit the corresponding packed signed-byte instruction.
#if defined(__CUDA_ARCH__) && __CUDA_ARCH__ >= 610
extern "C" __device__ __forceinline__ int __nv_idp4a_s_s_impl(int a, int b, int c) {
    int result;
    asm("dp4a.s32.s32 %0, %1, %2, %3;" : "=r"(result) : "r"(a), "r"(b), "r"(c));
    return result;
}
#endif
