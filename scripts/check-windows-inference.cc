// Run in the native build directory. See docs/windows-native-source.md.
#include <windows.h>
#include <iostream>
#include "onnxruntime_cxx_api.h"

int main() try {
  // ModelProto: IR 8, default opset 13, float[1] Identity(x) -> y.
  constexpr unsigned char model[] = {
      8, 8, 58, 55,
      10, 16, 10, 1, 'x', 18, 1, 'y', 34, 8, 'I','d','e','n','t','i','t','y',
      18, 1, 'g',
      90, 15, 10, 1, 'x', 18, 10, 10, 8, 8, 1, 18, 4, 10, 2, 8, 1,
      98, 15, 10, 1, 'y', 18, 10, 10, 8, 8, 1, 18, 4, 10, 2, 8, 1,
      66, 2, 16, 13};
  if (!LoadLibraryW(L"onnxruntime_providers_shared.dll")) return 2;
  Ort::Env env(ORT_LOGGING_LEVEL_WARNING, "native-check");
  Ort::SessionOptions opts;
  opts.SetIntraOpNumThreads(1);
  Ort::Session session(env, model, sizeof(model), opts);
  auto memory = Ort::MemoryInfo::CreateCpu(OrtArenaAllocator, OrtMemTypeDefault);
  float x = 42.5f;
  int64_t shape[] = {1};
  auto input = Ort::Value::CreateTensor<float>(memory, &x, 1, shape, 1);
  const char *inputs[] = {"x"}, *outputs[] = {"y"};
  auto result = session.Run(Ort::RunOptions{nullptr}, inputs, &input, 1, outputs, 1);
  auto y = result.at(0).GetTensorData<float>()[0];
  std::cout << "Identity(" << x << ") = " << y << std::endl;
  return y != x;
} catch (const std::exception &error) {
  std::cerr << error.what() << std::endl;
  return 3;
}
