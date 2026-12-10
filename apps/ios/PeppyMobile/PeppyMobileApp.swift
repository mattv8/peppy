import SwiftUI
import UIKit
#if canImport(PeppyNative)
import PeppyNative
#endif

@main
struct PeppyMobileApp: App {
    @State var model: AppModel
    @UIApplicationDelegateAdaptor(PushWakeDelegate.self) private var pushDelegate

    init() {
        let model = AppModel()
        model.registerBackgroundTasks()
        PushWakeDelegate.install(model: model)
        _model = State(initialValue: model)
    }

    var body: some Scene {
        WindowGroup {
            DeviceView(model: model)
                .onOpenURL { url in
                    _ = GoogleHostedSignIn.handle(url)
                }
        }
    }
}
