// Run with "swift tool/icon.swift" from app/ on macOS. Draw every size from
// the same vector paths rather than resampling small raster icons.
import Foundation
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

func draw(_ size:Int) -> Data {
    let canvas=CGContext(data:nil,width:size,height:size,bitsPerComponent:8,bytesPerRow:size*4,
        space:CGColorSpaceCreateDeviceRGB(),bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue)!
    canvas.scaleBy(x:CGFloat(size)/512,y:CGFloat(size)/512)
    let ink=CGColor(red:0x12/255.0,green:0x23/255.0,blue:0x3b/255.0,alpha:1)
    let mint=CGColor(red:0x78/255.0,green:0xef/255.0,blue:0xc7/255.0,alpha:1)
    let path=CGPath(roundedRect:CGRect(x:36,y:36,width:440,height:440),
        cornerWidth:103,cornerHeight:103,transform:nil)
    canvas.saveGState()
    canvas.setShadow(offset:CGSize(width:0,height:-7),blur:14,color:ink.copy(alpha:0.21))
    canvas.setFillColor(mint)
    canvas.addPath(path)
    canvas.fillPath()
    canvas.restoreGState()
    canvas.saveGState()
    canvas.addPath(path)
    canvas.clip()
    let colors=[CGColor(red:0.69,green:1,blue:0.85,alpha:1),mint,CGColor(red:0.17,green:0.81,blue:0.72,alpha:1)] as CFArray
    let gradient=CGGradient(colorsSpace:CGColorSpaceCreateDeviceRGB(), colors:colors,locations:[0,0.53,1])!
    canvas.drawLinearGradient(gradient,start:CGPoint(x:120,y:480),end:CGPoint(x:388,y:20),options:[])
    canvas.restoreGState()
    canvas.setLineWidth(29)
    canvas.setLineCap(.round)
    canvas.setLineJoin(.round)
    canvas.setStrokeColor(ink)
    canvas.move(to: CGPoint(x: 316,y:305))
    canvas.addLine(to:CGPoint(x:316,y:334))
    canvas.addQuadCurve(to:CGPoint(x:287,y:363),control:CGPoint(x:316,y:363))
    canvas.addLine(to:CGPoint(x:149,y:363))
    canvas.addQuadCurve(to:CGPoint(x:120,y:334),control:CGPoint(x:120,y:363))
    canvas.addLine(to:CGPoint(x:120,y:218))
    canvas.addQuadCurve(to:CGPoint(x:149,y:189),control:CGPoint(x:120,y:189))
    canvas.addLine(to:CGPoint(x:190,y:189))
    canvas.strokePath()
    canvas.addPath(CGPath(roundedRect:CGRect(x:247,y:148,width:145,height:115),cornerWidth:19,cornerHeight:19,transform:nil))
    canvas.strokePath()
    canvas.move(to:CGPoint(x:297,y:117))
    canvas.addLine(to:CGPoint(x:343,y:117))
    canvas.setLineWidth(15)
    canvas.strokePath()
    let output=NSMutableData()
    let dst=CGImageDestinationCreateWithData(output,UTType.png.identifier as CFString,1,nil)!
    CGImageDestinationAddImage(dst,canvas.makeImage()!,nil)
    precondition(CGImageDestinationFinalize(dst))
    return output as Data
}
let sizes=[16,32,64,128,256,512,1024]
let win=[16,32,48,64,128,256]
func le<T:FixedWidthInteger>(_ n:T)->Data{
    var value=n.littleEndian
    return withUnsafeBytes(of:&value){Data($0)}
}
var ico=Data([0,0,1,0,UInt8(win.count),0])
var images=Data()
for n in win {
    let bytes=draw(n)
    let b=UInt8(n%256)
    ico.append(Data([b,b,0,0,1,0,32,0]))
    ico.append(le(UInt32(bytes.count)))
    ico.append(le(UInt32(6+16*win.count+images.count)))
    images.append(bytes)
}
ico.append(images)
try ico.write(to:URL(fileURLWithPath:"windows/runner/resources/app_icon.ico"))
for n in sizes {
    let png=draw(n)
    try png.write(to:URL(fileURLWithPath:"macos/Runner/Assets.xcassets/AppIcon.appiconset/app_icon_\(n).png"))
    if n==512 {try png.write(to:URL(fileURLWithPath:"assets/desk.png"))}
}
