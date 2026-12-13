// Standalone test: c++ -std=c++14 rgba_frame_test.cc -o /tmp/rgba_frame_test
#include "rgba_frame.h"

#include <cassert>
#include <initializer_list>

namespace {
uint32_t frame_width = 0;
uint32_t frame_height = 0;
bool unstable = false;
int copies = 0;

int32_t Copy(uint64_t handle, uint8_t* dst, uint32_t capacity, uint32_t stride,
             uint32_t* width, uint32_t* height) {
  assert(handle == UINT64_MAX);
  ++copies;
  *width = frame_width;
  *height = frame_height;
  if (*width == 0 || *height == 0) {
    return 0;
  }
  if (unstable) {
    frame_width = frame_width == 12 ? 15 : 12;
  }
  const uint64_t row = uint64_t{*width} * 4;
  if (!dst || stride < row || uint64_t{stride} * (*height - 1) + row > capacity) {
    return -1;
  }
  for (uint32_t y = 0; y < *height; ++y) {
    for (uint32_t x = 0; x < *width; ++x) {
      auto* p = dst + y * stride + x * 4;
      p[0] = 42;
      p[1] = static_cast<uint8_t>(y);
      p[2] = static_cast<uint8_t>(x);
      p[3] = 255;
    }
  }
  return 1;
}
}  // namespace

int main() {
  desk::RgbaFrame frame(UINT64_MAX, Copy);
  uint32_t width = 0, height = 0;
  assert(!frame.Read(&width, &height));

  // Shrinks can succeed at the old stride. Check every pixel so row padding
  // and stale content would fail even if the new dimensions were correct.
  for (const auto& size : {std::make_pair(11u, 5u), {11u, 5u}, {4u, 5u},
                           {33u, 2u}, {33u, 6u}, {3840u, 2160u}}) {
    frame_width = size.first;
    frame_height = size.second;
    const auto* data = frame.Read(&width, &height);
    assert(data && width == frame_width && height == frame_height);
    for (uint32_t y = 0; y < height; ++y) {
      for (uint32_t x = 0; x < width; ++x) {
        auto* pixel = data + 4 * (y * width + x);
        assert(pixel[0] == static_cast<uint8_t>(x));
        assert(pixel[1] == static_cast<uint8_t>(y));
        assert(pixel[2] == 42 && pixel[3] == 255);
      }
    }
  }

  frame_width = 12;
  frame_height = 4;
  unstable = true;
  copies = 0;
  assert(!frame.Read(&width, &height) && copies == 3);
  unstable = false;
  assert(frame.Read(&width, &height));
  frame_width = frame_height = UINT32_MAX;
  assert(!frame.Read(&width, &height));
  frame_width = frame_height = 0;
  assert(!frame.Read(&width, &height));
}
