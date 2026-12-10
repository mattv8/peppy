import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

struct NativeHero: View {
    let title: String
    let detail: String

    var body: some View {
        let dark = PeppyTokens.dark
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 18) {
                Image(systemName: "iphone").font(.system(size: 42)).foregroundStyle(dark.Brand)
                Image(systemName: "arrow.right").foregroundStyle(dark.Accent)
                Image(systemName: "laptopcomputer").font(.system(size: 42)).foregroundStyle(dark.Accent)
            }.accessibilityHidden(true)
            Text(title).font(.title2.bold()).foregroundStyle(dark.TextStrong).accessibilityAddTraits(.isHeader)
            Text(detail).foregroundStyle(dark.TextPrimary)
        }.padding(24).frame(maxWidth: .infinity, alignment: .leading).background(dark.SurfaceChrome)
    }
}
