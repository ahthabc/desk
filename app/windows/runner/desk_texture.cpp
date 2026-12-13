#include "desk_texture.h"

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>
#include <flutter_texture_registrar.h>
#include <windows.h>

#include <cstring>
#include <map>
#include <memory>

#include "../../native/rgba_frame.h"

namespace {

desk::FrameCopy LoadFrameCopy() {
  // Use only the bundled DLL and keep it loaded for raster callbacks.
  HMODULE module = LoadLibraryExW(L"desk_ffi.dll", nullptr,
                                 LOAD_LIBRARY_SEARCH_APPLICATION_DIR |
                                     LOAD_LIBRARY_SEARCH_SYSTEM32);
  if (!module) {
    return nullptr;
  }
  FARPROC address = GetProcAddress(module, "desk_frame_copy");
  desk::FrameCopy copy = nullptr;
  static_assert(sizeof(address) == sizeof(copy));
  std::memcpy(&copy, &address, sizeof(copy));
  return copy;
}

struct DeskTexture {
  desk::RgbaFrame frame;
  FlutterDesktopPixelBuffer buffer{};

  static const FlutterDesktopPixelBuffer* Copy(size_t, size_t, void* context) {
    auto* texture = static_cast<DeskTexture*>(context);
    uint32_t width = 0, height = 0;
    auto* pixels = texture->frame.Read(&width, &height);
    if (!pixels) {
      return nullptr;
    }
    texture->buffer = {pixels, width, height, nullptr, nullptr};
    return &texture->buffer;
  }
};

using Textures = std::map<int64_t, std::unique_ptr<DeskTexture>>;

}  // namespace

void RegisterDeskTextures(flutter::FlutterEngine* engine) {
  auto registrar = FlutterDesktopRegistrarGetTextureRegistrar(
      engine->GetRegistrarForPlugin("DeskTexture"));
  flutter::MethodChannel<> channel(engine->messenger(), "desk/texture",
                                   &flutter::StandardMethodCodec::GetInstance());

  // Only the platform thread mutates this map. The engine's messenger owns
  // the handler and outlives the raster thread on window shutdown.
  channel.SetMethodCallHandler(
      [registrar, textures = std::make_shared<Textures>()](
          const auto& call, auto result) {
        const auto* args = call.arguments();
        const auto id = args ? args->TryGetLongValue() : std::nullopt;
        if (!id) {
          result->Error("argument", "Expected an integer");
          return;
        }
        const auto& method = call.method_name();
        if (method == "create") {
          static const auto copy = LoadFrameCopy();
          if (!copy) {
            result->Error("ffi", "desk_frame_copy unavailable");
            return;
          }
          auto texture = std::make_unique<DeskTexture>(
              DeskTexture{{static_cast<uint64_t>(*id), copy}});
          FlutterDesktopTextureInfo info{};
          info.type = kFlutterDesktopPixelBufferTexture;
          info.pixel_buffer_config = {DeskTexture::Copy, texture.get()};
          const int64_t texture_id =
              FlutterDesktopTextureRegistrarRegisterExternalTexture(registrar,
                                                                    &info);
          if (texture_id < 0) {
            result->Error("texture", "Cannot register texture");
            return;
          }
          textures->emplace(texture_id, std::move(texture));
          result->Success(flutter::EncodableValue(texture_id));
          return;
        }
        const auto found = textures->find(*id);
        if (method == "mark") {
          if (found != textures->end()) {
            FlutterDesktopTextureRegistrarMarkExternalTextureFrameAvailable(
                registrar, *id);
          }
        } else if (method == "dispose") {
          if (found != textures->end()) {
            // Unregister is asynchronous. The raster thread may still be
            // uploading the last frame when Dart disposes the texture.
            auto* texture = found->second.release();
            textures->erase(found);
            FlutterDesktopTextureRegistrarUnregisterExternalTexture(
                registrar, *id,
                [](void* data) { delete static_cast<DeskTexture*>(data); },
                texture);
          }
        } else {
          result->NotImplemented();
          return;
        }
        result->Success();
      });
}
