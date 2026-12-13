import CoreVideo
import Testing

@testable import desk_app

struct RunnerTests {
  @Test func noFrame() {
    let texture = DeskTexture(handle: 1) { _, _, _, _, width, height in
      width.pointee = 0
      height.pointee = 0
      return 0
    }
    #expect(texture.copyPixelBuffer() == nil)
  }

  @Test func resizeDuringCopy() throws {
    // Query a larger image, then deliver a smaller one that still fits the
    // old allocation. Its right and bottom edges must never be displayed.
    let texture = DeskTexture(handle: 42) { handle, dst, capacity, stride, width, height in
      guard handle == 42 else { return 0 }
      width.pointee = dst == nil ? 80 : 3
      height.pointee = dst == nil ? 4 : 2
      guard let dst, stride >= 12, capacity >= stride + 12 else { return -1 }
      for row in 0..<2 {
        for col in 0..<3 {
          let offset = row * Int(stride) + col * 4
          dst[offset] = 21
          dst[offset + 1] = 63
          dst[offset + 2] = 127
          dst[offset + 3] = 255
        }
      }
      return 1
    }
    let buffer = try #require(texture.copyPixelBuffer()?.takeRetainedValue())
    #expect(CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA)
    #expect(CVPixelBufferGetWidth(buffer) == 3)
    #expect(CVPixelBufferGetHeight(buffer) == 2)
    try #require(CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess)
    defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
    let base = try #require(CVPixelBufferGetBaseAddress(buffer))
    let lastPixel = base.advanced(by: CVPixelBufferGetBytesPerRow(buffer) + 8)
    #expect(lastPixel.load(as: UInt32.self) == 0xff7f3f15)
  }
}
