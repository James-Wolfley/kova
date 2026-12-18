// Freestanding so the compiler and PE embedding test also works before xwin
// setup. Use only the CUDA launch ABI and the system CRT's initializer table.
struct dim3 {
    unsigned x, y, z;
    constexpr dim3(unsigned x, unsigned y = 1, unsigned z = 1) : x(x), y(y), z(z) {}
};
using cudaStream_t = void *;
extern "C" int __cudaPushCallConfiguration(dim3, dim3, size_t = 0, cudaStream_t = nullptr);
extern "C" int cudaLaunchKernel(const void *, dim3, dim3, void **, size_t, cudaStream_t);
extern "C" __attribute__((global)) void increment(int *x) { ++*x; }

#ifndef __CUDA_ARCH__
using init = void (*)();
extern "C" void _initterm(init *, init *);
extern "C" void exit(int);
extern "C" int cudaMallocManaged(void **, size_t, unsigned);
extern "C" int cudaDeviceSynchronize();
extern "C" int cudaFree(void *);

#pragma section(".CRT$XCA", read)
#pragma section(".CRT$XCZ", read)
__declspec(allocate(".CRT$XCA")) init first = nullptr;
__declspec(allocate(".CRT$XCZ")) init last = nullptr;

extern "C" void start() {
    _initterm(&first, &last);
    void *data = nullptr;
    if (cudaMallocManaged(&data, sizeof(int), 1)) exit(1);
    int *x = static_cast<int *>(data);
    *x = 41;
    increment<<<1, 1>>>(x);
    int error = cudaDeviceSynchronize() || *x != 42;
    cudaFree(x);
    exit(error);
}
#endif
