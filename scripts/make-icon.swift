// Draws the app icon (1024×1024 PNG) used by build-app.sh.
//
//   swift scripts/make-icon.swift out.png
//
// A black, slightly raised squircle on Apple's icon grid (824 px body, 100 px
// margin) with a `</>` mark in the editor's accent blue.

import AppKit
import CoreGraphics

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon.png"
let size = 1024
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
guard let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                          space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { exit(1) }

func rgb(_ r: Int, _ g: Int, _ b: Int, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: a)
}

// Body: 824×824 at (100, 100), corner radius ≈ 22.4% (macOS squircle).
let body = CGRect(x: 100, y: 100, width: 824, height: 824)
let path = CGPath(roundedRect: body, cornerWidth: 185, cornerHeight: 185, transform: nil)

// Drop shadow under the body.
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -14), blur: 36, color: rgb(0, 0, 0, 0.45))
ctx.addPath(path)
ctx.setFillColor(rgb(1, 4, 9))
ctx.fillPath()
ctx.restoreGState()

// Fill: near-black vertical gradient (lighter at the top).
ctx.saveGState()
ctx.addPath(path)
ctx.clip()
let grad = CGGradient(colorsSpace: cs, colors: [rgb(28, 33, 40), rgb(6, 9, 14)] as CFArray, locations: [0, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
// A soft accent glow behind the mark.
let glow = CGGradient(colorsSpace: cs, colors: [rgb(88, 166, 255, 0.22), rgb(88, 166, 255, 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(glow, startCenter: CGPoint(x: 512, y: 500), startRadius: 0, endCenter: CGPoint(x: 512, y: 500), endRadius: 380, options: [])
ctx.restoreGState()

// Lit top edge, dark bottom edge: the raised look the UI uses.
ctx.saveGState()
ctx.addPath(path)
ctx.clip()
ctx.addPath(CGPath(roundedRect: body.insetBy(dx: 2, dy: 2), cornerWidth: 183, cornerHeight: 183, transform: nil))
ctx.setLineWidth(4)
let edge = CGGradient(colorsSpace: cs, colors: [rgb(255, 255, 255, 0.18), rgb(255, 255, 255, 0.02)] as CFArray, locations: [0, 1])!
ctx.replacePathWithStrokedPath()
ctx.clip()
ctx.drawLinearGradient(edge, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 500), options: [])
ctx.restoreGState()

// The mark: `<` `/` `>` as round-capped strokes.
let accentTop = rgb(121, 192, 255)
let accentBottom = rgb(56, 139, 253)
let mark = CGMutablePath()
// <
mark.move(to: CGPoint(x: 372, y: 652))
mark.addLine(to: CGPoint(x: 248, y: 512))
mark.addLine(to: CGPoint(x: 372, y: 372))
// >
mark.move(to: CGPoint(x: 652, y: 652))
mark.addLine(to: CGPoint(x: 776, y: 512))
mark.addLine(to: CGPoint(x: 652, y: 372))
// /
mark.move(to: CGPoint(x: 564, y: 690))
mark.addLine(to: CGPoint(x: 460, y: 334))
ctx.saveGState()
ctx.addPath(mark)
ctx.setLineWidth(58)
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
ctx.replacePathWithStrokedPath()
ctx.clip()
let markGrad = CGGradient(colorsSpace: cs, colors: [accentTop, accentBottom] as CFArray, locations: [0, 1])!
ctx.drawLinearGradient(markGrad, start: CGPoint(x: 512, y: 700), end: CGPoint(x: 512, y: 320), options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
ctx.restoreGState()

guard let img = ctx.makeImage() else { exit(1) }
let rep = NSBitmapImageRep(cgImage: img)
guard let png = rep.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: out))
