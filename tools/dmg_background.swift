// Build-only artwork, drawn with macOS fonts at 2x. No window is created.
import AppKit

let output = CommandLine.arguments[1]
let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1440, pixelsHigh: 880,
                             bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                             isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0,
                             bitsPerPixel: 0)!
bitmap.size = NSSize(width: 720, height: 440)
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
let bounds = NSRect(x: 0, y: 0, width: 720, height: 440)
NSGradient(starting: NSColor(srgbRed: 0.98, green: 0.98, blue: 1, alpha: 1),
           ending: NSColor(srgbRed: 0.90, green: 0.91, blue: 0.98, alpha: 1))!
    .draw(in: bounds, angle: -90)
func text(_ value: String, y: CGFloat, size: CGFloat, weight: NSFont.Weight, color: NSColor) {
    let style = NSMutableParagraphStyle()
    style.alignment = .center
    (value as NSString).draw(in: NSRect(x: 24, y: y, width: 672, height: size * 1.5),
        withAttributes: [.font: NSFont.systemFont(ofSize: size, weight: weight),
                         .foregroundColor: color, .paragraphStyle: style])
}
let ink = NSColor(srgbRed: 0.13, green: 0.14, blue: 0.23, alpha: 1)
text("Limen", y: 340, size: 34, weight: .semibold, color: ink)
text("Drag Limen to Applications", y: 303, size: 18, weight: .regular, color: ink)
let arrow = NSBezierPath()
arrow.move(to: NSPoint(x: 320, y: 202))
arrow.line(to: NSPoint(x: 400, y: 202))
arrow.move(to: NSPoint(x: 385, y: 217))
arrow.line(to: NSPoint(x: 400, y: 202))
arrow.line(to: NSPoint(x: 385, y: 187))
arrow.lineWidth = 3
arrow.lineCapStyle = .round
arrow.lineJoinStyle = .round
NSColor(srgbRed: 0.37, green: 0.40, blue: 0.72, alpha: 1).setStroke()
arrow.stroke()
text("Open Limen from Applications to get started.", y: 43, size: 14,
     weight: .regular, color: NSColor(srgbRed: 0.36, green: 0.37, blue: 0.46, alpha: 1))
NSGraphicsContext.restoreGraphicsState()
try bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: output))
