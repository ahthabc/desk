#ifndef DESK_NATIVE_RGBA_FRAME_H_
#define DESK_NATIVE_RGBA_FRAME_H_

#include <cstdint>
#include <memory>
#include <new>
#include <utility>

namespace desk {

using FrameCopy = int32_t (*)(uint64_t, uint8_t*, uint32_t, uint32_t,
                              uint32_t*, uint32_t*);

// One buffer per texture, accessed only on Flutter's raster thread. Both
// desktop OpenGL embedders upload tightly packed RGBA pixels synchronously.
class RgbaFrame {
 public:
  RgbaFrame(uint64_t handle, FrameCopy copy) : handle_(handle), copy_(copy) {}

  const uint8_t* Read(uint32_t* width, uint32_t* height) {
    // The initial null buffer queries the size. In steady state this takes
    // one FFI call. Retry a resize, including a smaller frame that fit but
    // was written at the previous row stride.
    for (int attempt = 0; attempt < 3; ++attempt) {
      const int32_t status = copy_(handle_, pixels_.get(), capacity_, stride_,
                                   width, height);
      if (status == 0 || *width == 0 || *height == 0 ||
          *width > UINT32_MAX / 4 / *height) {
        return nullptr;
      }
      const uint32_t stride = *width * 4;
      const uint32_t bytes = stride * *height;
      if (status == 1 && stride == stride_ && bytes <= capacity_) {
        for (uint32_t i = 0; i < bytes; i += 4) {
          std::swap(pixels_[i], pixels_[i + 2]);
        }
        return pixels_.get();
      }

      if (capacity_ != bytes) {
        pixels_.reset(new (std::nothrow) uint8_t[bytes]);
        capacity_ = pixels_ ? bytes : 0;
        if (!pixels_) {
          return nullptr;
        }
      }
      stride_ = stride;
    }
    return nullptr;
  }

 private:
  const uint64_t handle_;
  const FrameCopy copy_;
  std::unique_ptr<uint8_t[]> pixels_;
  uint32_t capacity_ = 0;
  uint32_t stride_ = 0;
};

}  // namespace desk

#endif  // DESK_NATIVE_RGBA_FRAME_H_
