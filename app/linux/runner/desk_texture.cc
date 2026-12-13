#include "desk_texture.h"

#include <dlfcn.h>

#include <map>

#include "../../native/rgba_frame.h"

namespace {

desk::FrameCopy load_frame_copy() {
  g_autofree gchar* exe = g_file_read_link("/proc/self/exe", nullptr);
  if (!exe) {
    return nullptr;
  }
  g_autofree gchar* dir = g_path_get_dirname(exe);
  g_autofree gchar* path =
      g_build_filename(dir, "lib", "libdesk_ffi.so", nullptr);
  // Keep the bundled library loaded until all raster callbacks have stopped.
  void* module = dlopen(path, RTLD_NOW | RTLD_LOCAL);
  return module ? reinterpret_cast<desk::FrameCopy>(
                      dlsym(module, "desk_frame_copy"))
                : nullptr;
}

struct DeskTexture {
  FlPixelBufferTexture parent_instance;
  desk::RgbaFrame* frame;
  GAsyncQueue* retired;
};

using DeskTextureClass = FlPixelBufferTextureClass;
G_DEFINE_TYPE(DeskTexture, desk_texture, fl_pixel_buffer_texture_get_type())

static gboolean copy_pixels(FlPixelBufferTexture* texture, const uint8_t** out,
                            uint32_t* width, uint32_t* height, GError**) {
  auto* self = reinterpret_cast<DeskTexture*>(texture);
  // Flutter Linux looks up a borrowed texture before entering copy_pixels
  // and uploads the pointer after it returns. The next raster callback is
  // a safe point to release previously unregistered textures.
  while (auto* old = g_async_queue_try_pop(self->retired)) {
    if (old == self) {
      g_async_queue_push(self->retired, old);
      break;
    }
    g_object_unref(old);
  }

  *out = self->frame->Read(width, height);
  if (!*out) {
    // A Texture can paint before the first frame or after desk_close.
    static const uint8_t transparent[] = {0, 0, 0, 0};
    *out = transparent;
    *width = *height = 1;
  }
  return TRUE;
}

static void desk_texture_finalize(GObject* object) {
  delete reinterpret_cast<DeskTexture*>(object)->frame;
  G_OBJECT_CLASS(desk_texture_parent_class)->finalize(object);
}

static void desk_texture_class_init(DeskTextureClass* klass) {
  G_OBJECT_CLASS(klass)->finalize = desk_texture_finalize;
  FL_PIXEL_BUFFER_TEXTURE_CLASS(klass)->copy_pixels = copy_pixels;
}

static void desk_texture_init(DeskTexture* self) {}

struct Textures {
  FlTextureRegistrar* registrar;
  std::map<int64_t, FlTexture*> active;
  GAsyncQueue* retired = g_async_queue_new_full(g_object_unref);

  // The messenger closes its channels after shutting down the raster thread.
  ~Textures() {
    for (const auto& entry : active) {
      g_object_unref(entry.second);
    }
    g_async_queue_unref(retired);
  }
};

static void handle_call(FlMethodChannel*, FlMethodCall* call, gpointer data) {
  auto* textures = static_cast<Textures*>(data);
  FlValue* args = fl_method_call_get_args(call);
  if (!args || fl_value_get_type(args) != FL_VALUE_TYPE_INT) {
    fl_method_call_respond_error(call, "argument", "Expected an integer",
                                 nullptr, nullptr);
    return;
  }
  const int64_t id = fl_value_get_int(args);
  const gchar* method = fl_method_call_get_name(call);
  auto* registrar = textures->registrar;
  if (g_str_equal(method, "create")) {
    static const auto copy = load_frame_copy();
    if (!copy) {
      fl_method_call_respond_error(call, "ffi", "desk_frame_copy unavailable",
                                   nullptr, nullptr);
      return;
    }
    auto* texture = static_cast<DeskTexture*>(
        g_object_new(desk_texture_get_type(), nullptr));
    texture->frame = new desk::RgbaFrame(static_cast<uint64_t>(id), copy);
    texture->retired = textures->retired;
    if (!fl_texture_registrar_register_texture(registrar, FL_TEXTURE(texture))) {
      g_object_unref(texture);
      fl_method_call_respond_error(call, "texture", "Cannot register texture",
                                   nullptr, nullptr);
      return;
    }
    const int64_t texture_id = fl_texture_get_id(FL_TEXTURE(texture));
    textures->active.emplace(texture_id, FL_TEXTURE(texture));
    g_autoptr(FlValue) value = fl_value_new_int(texture_id);
    fl_method_call_respond_success(call, value, nullptr);
    return;
  }

  const auto found = textures->active.find(id);
  if (g_str_equal(method, "mark")) {
    if (found != textures->active.end()) {
      fl_texture_registrar_mark_texture_frame_available(registrar,
                                                        found->second);
    }
  } else if (g_str_equal(method, "dispose")) {
    if (found != textures->active.end()) {
      fl_texture_registrar_unregister_texture(registrar, found->second);
      g_async_queue_push(textures->retired, found->second);
      textures->active.erase(found);
    }
  } else {
    fl_method_call_respond_not_implemented(call, nullptr);
    return;
  }
  fl_method_call_respond_success(call, nullptr, nullptr);
}

}  // namespace

void register_desk_textures(FlEngine* engine) {
  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  g_autoptr(FlMethodChannel) channel = fl_method_channel_new(
      fl_engine_get_binary_messenger(engine), "desk/texture", FL_METHOD_CODEC(codec));
  auto* textures = new Textures();
  textures->registrar = fl_engine_get_texture_registrar(engine);
  fl_method_channel_set_method_call_handler(
      channel, handle_call, textures,
      [](gpointer data) { delete static_cast<Textures*>(data); });
}
