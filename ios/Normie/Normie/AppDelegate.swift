import Foundation
import NormieCoreBinary
import UIKit

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        if ProcessInfo.processInfo.arguments.contains("--fake")
            || ProcessInfo.processInfo.environment["NORMIE_PROVIDER"] == "fake"
        {
            normie_ios_set_use_fake(true)
        }
        if let appSupport = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first
        {
            let userDataDir = appSupport.appendingPathComponent("normie", isDirectory: true)
            userDataDir.path.withCString { cstr in
                normie_ios_set_user_data_dir(cstr)
            }
        }
        return true
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(
            name: "Default Configuration",
            sessionRole: connectingSceneSession.role
        )
        config.delegateClass = SceneDelegate.self
        return config
    }
}
