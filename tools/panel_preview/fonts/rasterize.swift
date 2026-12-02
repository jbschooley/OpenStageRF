// SPDX-License-Identifier: AGPL-3.0-or-later
// Produce a bounded 4-bit ASCII font for no_std targets. Uses a local OFL font.
import Foundation
import CoreText
import CoreGraphics
let source=CommandLine.arguments[1], output=CommandLine.arguments[2]
let url=URL(fileURLWithPath:source)
let descriptors=CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as! [CTFontDescriptor]
let descriptor=descriptors.first!
for px in [10,14,16,20] {
 let font=CTFontCreateWithFontDescriptor(descriptor,CGFloat(px),nil)
 let ascent=Int(ceil(CTFontGetAscent(font))), descent=Int(ceil(CTFontGetDescent(font)))
 let w=px+4,h=ascent+descent
 var data=[UInt8](),advances=[UInt8]()
 for code in 32...126 {
  var scalar=UniChar(code),glyph=CGGlyph()
  CTFontGetGlyphsForCharacters(font,&scalar,&glyph,1)
  var advance=CGSize();CTFontGetAdvancesForGlyphs(font,.horizontal,&glyph,&advance,1)
  advances.append(UInt8(max(1,Int(advance.width.rounded()))))
  var bitmap=[UInt8](repeating:0,count:w*h)
  bitmap.withUnsafeMutableBytes { ptr in
   let context=CGContext(data:ptr.baseAddress,width:w,height:h,bitsPerComponent:8,bytesPerRow:w,space:CGColorSpaceCreateDeviceGray(),bitmapInfo:CGImageAlphaInfo.none.rawValue)!
   context.setAllowsAntialiasing(true);context.setShouldAntialias(true);context.setShouldSmoothFonts(false)
   context.setFillColor(gray:1,alpha:1)
   var point=CGPoint(x:0,y:descent)
   CTFontDrawGlyphs(font,&glyph,&point,1,context)
  }
  // CoreGraphics rows already match a top-down bitmap.
  var nibbles=[UInt8]()
  for value in bitmap {nibbles.append(UInt8((Int(value)*15+127)/255))}
  if nibbles.count%2 != 0 {nibbles.append(0)}
  for i in stride(from:0,to:nibbles.count,by:2) {data.append(nibbles[i]<<4 | nibbles[i+1])}
 }
 let prefix="\(output)/sans\(px)"
 try Data(data).write(to:URL(fileURLWithPath:prefix+".bin"))
 try Data(advances).write(to:URL(fileURLWithPath:prefix+".adv"))
 print("\(px): cell \(w)x\(h), baseline \(ascent), glyph stride \((w*h+1)/2), \(data.count) bytes")
}
