import CoreVideo
import FlutterMacOS

typealias DeskFrameCopy = @convention(c) (
  UInt64, UnsafeMutablePointer<UInt8>?, UInt32, UInt32,
  UnsafeMutablePointer<UInt32>, UnsafeMutablePointer<UInt32>
) -> Int32

// Flutter owns a reference to each registered texture. Only the raster thread
// accesses its pool, and CoreVideo recycles buffers after the GPU releases them.
final class DeskTexture: NSObject, FlutterTexture {
  private let handle: UInt64
  private let copyFrame: DeskFrameCopy
  private var pool: CVPixelBufferPool?
  private var size: (UInt32, UInt32) = (0, 0)

  init(handle: UInt64, copyFrame: @escaping DeskFrameCopy) {
    self.handle = handle
    self.copyFrame = copyFrame
  }

  private func buffer(width: UInt32, height: UInt32) -> CVPixelBuffer? {
    guard width > 0, height > 0, width <= UInt32.max / 4 / height else { return nil }
    if size != (width, height) {
      let attributes: [CFString: Any] = [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
        kCVPixelBufferWidthKey: width,
        kCVPixelBufferHeightKey: height,
        kCVPixelBufferMetalCompatibilityKey: true,
        kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
      ]
      var newPool: CVPixelBufferPool?
      guard CVPixelBufferPoolCreate(nil, nil, attributes as CFDictionary, &newPool)
        == kCVReturnSuccess else { return nil }
      pool = newPool
      size = (width, height)
    }
    guard let pool else { return nil }
    var pixelBuffer: CVPixelBuffer?
    guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pixelBuffer)
      == kCVReturnSuccess else { return nil }
    return pixelBuffer
  }

  func copyPixelBuffer() -> Unmanaged<CVPixelBuffer>? {
    var width: UInt32 = 0
    var height: UInt32 = 0
    guard copyFrame(handle, nil, 0, 0, &width, &height) == -1 else { return nil }

    // Resolution may change between the size query and the copy. Never publish
    // an old-size surface with uninitialized borders, even if the copy fit.
    for _ in 0..<2 {
      guard let pixelBuffer = buffer(width: width, height: height),
            let stride = UInt32(exactly: CVPixelBufferGetBytesPerRow(pixelBuffer)),
            let capacity = UInt32(exactly: CVPixelBufferGetDataSize(pixelBuffer)),
            CVPixelBufferLockBaseAddress(pixelBuffer, []) == kCVReturnSuccess else { return nil }
      defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, []) }
      guard let base = CVPixelBufferGetBaseAddress(pixelBuffer) else { return nil }
      let status = copyFrame(handle, base.assumingMemoryBound(to: UInt8.self),
                             capacity, stride, &width, &height)
      if status == 0 { return nil }
      if status == 1 && size == (width, height) {
        return Unmanaged.passRetained(pixelBuffer)
      }
    }
    return nil
  }
}

final class DeskTexturePlugin: NSObject, FlutterPlugin {
  private let registry: FlutterTextureRegistry
  private var active = Set<Int64>()

  // Keep the same library as Dart FFI loaded for the life of the process.
  private static let copyFrame: DeskFrameCopy? = {
    guard let path = Bundle.main.privateFrameworksURL?
            .appendingPathComponent("libdesk_ffi.dylib").path,
          let module = dlopen(path, RTLD_NOW | RTLD_LOCAL),
          let symbol = dlsym(module, "desk_frame_copy") else { return nil }
    return unsafeBitCast(symbol, to: DeskFrameCopy.self)
  }()

  private init(registry: FlutterTextureRegistry) {
    self.registry = registry
  }

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(name: "desk/texture", binaryMessenger: registrar.messenger)
    registrar.addMethodCallDelegate(DeskTexturePlugin(registry: registrar.textures), channel: channel)
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    guard let id = call.arguments as? Int64 else {
      result(FlutterError(code: "argument", message: "Expected an integer", details: nil))
      return
    }
    switch call.method {
    case "create":
      guard let copyFrame = Self.copyFrame else {
        result(FlutterError(code: "ffi", message: "desk_frame_copy unavailable", details: nil))
        return
      }
      let texture = DeskTexture(handle: UInt64(bitPattern: id), copyFrame: copyFrame)
      let textureId = registry.register(texture)
      guard textureId != 0 else {
        result(FlutterError(code: "texture", message: "Cannot register texture", details: nil))
        return
      }
      active.insert(textureId)
      result(textureId)
    case "mark":
      if active.contains(id) { registry.textureFrameAvailable(id) }
      result(nil)
    case "dispose":
      if active.remove(id) != nil { registry.unregisterTexture(id) }
      result(nil)
    default:
      result(FlutterMethodNotImplemented)
    }
  }
}
