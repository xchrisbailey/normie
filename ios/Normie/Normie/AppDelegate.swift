import Foundation
import NormieCoreBinary
import UIKit

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        ReaderWebViewBridge.registerWithRust()
        let isXCTest = ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
        if isXCTest
            || ProcessInfo.processInfo.arguments.contains("--fake")
            || ProcessInfo.processInfo.environment["NORMIE_PROVIDER"] == "fake"
        {
            normie_ios_set_use_fake(true)
        }
        if isXCTest {
            let testDir = FileManager.default.temporaryDirectory
                .appendingPathComponent("normie-xctest-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
            testDir.path.withCString { cstr in
                normie_ios_set_user_data_dir(cstr)
            }
        } else if let appSupport = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first
        {
            let userDataDir = appSupport.appendingPathComponent("normie", isDirectory: true)
            userDataDir.path.withCString { cstr in
                normie_ios_set_user_data_dir(cstr)
            }
        }
        configureGoogleOAuthClient()
        GoogleOAuthPresenter.shared.register()
        return true
    }

    private func configureGoogleOAuthClient() {
        let clientID = (Bundle.main.object(forInfoDictionaryKey: "GoogleOAuthClientID") as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let reversedScheme = oauthCallbackSchemeFromBundle()

        switch (clientID, reversedScheme) {
        case let (.some(cid), .some(scheme)) where !cid.isEmpty && !scheme.isEmpty:
            cid.withCString { cidPtr in
                scheme.withCString { schemePtr in
                    normie_ios_set_google_oauth_client(cidPtr, schemePtr)
                }
            }
        case let (.some(cid), _) where !cid.isEmpty:
            cid.withCString { cidPtr in
                normie_ios_set_google_oauth_client(cidPtr, nil)
            }
        case let (_, .some(scheme)) where !scheme.isEmpty:
            scheme.withCString { schemePtr in
                normie_ios_set_google_oauth_client(nil, schemePtr)
            }
        default:
            normie_ios_set_google_oauth_client(nil, nil)
        }
    }

    private func oauthCallbackSchemeFromBundle() -> String? {
        guard let urlTypes = Bundle.main.object(forInfoDictionaryKey: "CFBundleURLTypes") as? [[String: Any]] else {
            return nil
        }
        if let oauthEntry = urlTypes.first(where: { ($0["CFBundleURLName"] as? String) == "dev.normie.app.oauth" }),
           let schemes = oauthEntry["CFBundleURLSchemes"] as? [String],
           let first = schemes.first(where: { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty })
        {
            return first.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return nil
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
