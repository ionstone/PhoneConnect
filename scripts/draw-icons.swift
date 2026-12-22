// Draws PhoneConnect's Dock and menu bar icons. Run scripts/make-icons.sh.
import AppKit

let rgb = CGColorSpace(name: CGColorSpace.sRGB)!

func color(_ hex: Int, alpha: CGFloat = 1) -> CGColor {
    let channels = [16, 8, 0].map { CGFloat((hex >> $0) & 255) / 255 }
    return CGColor(colorSpace: rgb, components: channels + [alpha])!
}

func render(_ size: Int, to path: String, draw: (CGContext) -> Void) throws {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
        bytesPerRow: 0, bitsPerPixel: 0)!
    let context = NSGraphicsContext(bitmapImageRep: rep)!.cgContext
    context.translateBy(x: 0, y: CGFloat(size))
    context.scaleBy(x: 1, y: -1)
    draw(context)
    try rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: path))
}

// The four curves ease into the straight sides of the macOS icon grid.
func tilePath() -> CGPath {
    let path = CGMutablePath()
    path.move(to: CGPoint(x: 378, y: 100))
    var turn = CGAffineTransform.identity
    for _ in 0..<4 {
        path.addLine(to: CGPoint(x: 646, y: 100), transform: turn)
        path.addCurve(to: CGPoint(x: 924, y: 378),
                      control1: CGPoint(x: 853, y: 100),
                      control2: CGPoint(x: 924, y: 171), transform: turn)
        turn = turn.translatedBy(x: 1024, y: 0).rotated(by: .pi / 2)
    }
    path.closeSubpath()
    return path
}

// A single tapered receiver, with the two ends reflected across its diagonal.
func phoneMark() -> CGPath {
    let path = CGMutablePath()
    func curve(_ x1: CGFloat, _ y1: CGFloat, _ x2: CGFloat, _ y2: CGFloat,
               _ x: CGFloat, _ y: CGFloat) {
        path.addCurve(to: CGPoint(x: x, y: y), control1: CGPoint(x: x1, y: y1),
                      control2: CGPoint(x: x2, y: y2))
    }
    path.move(to: CGPoint(x: 250, y: 344))
    curve(250, 301, 273, 271, 311, 254)
    curve(331, 245, 346, 250, 357, 267)
    path.addLine(to: CGPoint(x: 415, y: 362))
    curve(424, 377, 424, 390, 416, 406)
    path.addLine(to: CGPoint(x: 396, y: 446))
    curve(389, 460, 391, 476, 401, 490)
    curve(434, 535, 489, 590, 534, 623)
    curve(548, 633, 564, 635, 578, 628)
    path.addLine(to: CGPoint(x: 618, y: 608))
    curve(634, 600, 647, 600, 662, 609)
    path.addLine(to: CGPoint(x: 757, y: 667))
    curve(774, 678, 779, 693, 770, 713)
    curve(753, 751, 723, 774, 680, 774)
    curve(507, 774, 250, 517, 250, 344)
    path.closeSubpath()
    return path
}

func wash(_ context: CGContext, _ colors: [CGColor], from start: CGPoint, to end: CGPoint) {
    let gradient = CGGradient(colorsSpace: rgb, colors: colors as CFArray, locations: nil)!
    context.drawLinearGradient(gradient, start: start, end: end,
                               options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
}

// Clip the light to a narrow strip just inside the silhouette.
func rim(_ context: CGContext, path: CGPath, width: CGFloat, colors: [CGColor],
         from start: CGPoint, to end: CGPoint) {
    context.saveGState()
    context.addPath(path.copy(strokingWithWidth: width * 2, lineCap: .round,
                              lineJoin: .round, miterLimit: 1))
    context.clip()
    wash(context, colors, from: start, to: end)
    context.restoreGState()
}

guard CommandLine.arguments.count == 3 else {
    fatalError("usage: draw-icons.swift <app-icon.png> <tray-icon.png>")
}

try render(1024, to: CommandLine.arguments[1]) { context in
    let tile = tilePath()
    context.saveGState()
    context.setShadow(offset: CGSize(width: 0, height: -9), blur: 21, color: color(0, alpha: 0.22))
    context.addPath(tile)
    context.setFillColor(color(0x2BC549))
    context.fillPath()
    context.restoreGState()

    context.addPath(tile)
    context.clip()
    wash(context, [color(0x55F274), color(0x40DD5D), color(0x2DC648), color(0x23BD41)],
         from: CGPoint(x: 512, y: 120), to: CGPoint(x: 512, y: 890))

    // Feather the glass edge, strongest towards the upper left and lower right.
    for inset in 1...18 {
        let opacity = CGFloat(19 - inset) / 175
        rim(context, path: tile, width: CGFloat(inset),
            colors: [color(0xFFFFFF, alpha: opacity), color(0xFFFFFF, alpha: 0.002),
                     color(0xFFFFFF, alpha: opacity * 0.78)],
            from: CGPoint(x: 215, y: 164), to: CGPoint(x: 844, y: 904))
    }

    let mark = phoneMark()
    context.saveGState()
    context.setShadow(offset: CGSize(width: 7, height: -10), blur: 22, color: color(0x067719, alpha: 0.17))
    context.addPath(mark)
    context.setFillColor(color(0xC5F6D0))
    context.fillPath()
    context.restoreGState()

    context.addPath(mark)
    context.clip()
    wash(context, [color(0xFFFFFF), color(0xF5FFF8), color(0xD7FADF), color(0xA6E7B5)],
         from: CGPoint(x: 512, y: 311), to: CGPoint(x: 512, y: 730))
    for inset in 1...16 {
        let opacity = CGFloat(17 - inset) / 90
        rim(context, path: mark, width: CGFloat(inset),
            colors: [color(0xFFFFFF, alpha: opacity), color(0xFFFFFF, alpha: opacity * 0.5)],
            from: CGPoint(x: 430, y: 500), to: CGPoint(x: 680, y: 770))
    }
}

try render(64, to: CommandLine.arguments[2]) { context in
    context.translateBy(x: 32, y: 32)
    context.scaleBy(x: 0.101, y: 0.101)
    context.translateBy(x: -512, y: -512)
    context.addPath(phoneMark())
    context.setFillColor(color(0))
    context.setStrokeColor(color(0))
    context.setLineWidth(12)
    context.drawPath(using: .fillStroke)
}
