#include <cuda_runtime.h>

// Built with the same cubins and PTX as ggml-cuda. Querying attributes
// checks that the driver can load an image without launching a kernel.
static __global__ void kova_cuda_probe() {}

extern "C" bool kova_cuda_usable(int ordinal);

bool kova_cuda_usable(int ordinal) {
    int count = 0;
    int previous = 0;
    cudaDeviceProp props = {};
    cudaFuncAttributes attributes = {};
    // ggml-cuda 0.1.161 maps virtual devices round-robin.
    if (cudaGetDeviceCount(&count) != cudaSuccess || count == 0 ||
        cudaGetDeviceProperties(&props, ordinal % count) != cudaSuccess) {
        (void) cudaGetLastError();
        return false;
    }
    if (props.major * 10 + props.minor < 75) {
        return false;
    }
    if (cudaGetDevice(&previous) != cudaSuccess) {
        (void) cudaGetLastError();
        return false;
    }
    const int device = ordinal % count;
    const bool usable = cudaSetDevice(device) == cudaSuccess &&
        cudaFuncGetAttributes(&attributes, kova_cuda_probe) == cudaSuccess;
    if (!usable) {
        (void) cudaGetLastError();
    }
    if (previous != device && cudaSetDevice(previous) != cudaSuccess) {
        (void) cudaGetLastError();
    }
    return usable;
}
