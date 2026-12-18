import NormieCoreBinary
import RuneView
import UIKit

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private(set) var runeViewController: RuneViewController?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }

        let controller = RuneViewController(factory: { normie_ios_create_view() })
        self.runeViewController = controller

        let window = UIWindow(windowScene: windowScene)
        window.rootViewController = controller
        self.window = window
        window.makeKeyAndVisible()

        for urlContext in connectionOptions.urlContexts {
            RuneViewHandle.openURL(urlContext.url)
        }
        if let activity = connectionOptions.userActivities.first,
           let webpageURL = activity.webpageURL
        {
            RuneViewHandle.openURL(webpageURL)
        }
    }

    func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        for urlContext in URLContexts {
            RuneViewHandle.openURL(urlContext.url)
        }
    }

    func scene(_ scene: UIScene, continue userActivity: NSUserActivity) {
        if let webpageURL = userActivity.webpageURL {
            RuneViewHandle.openURL(webpageURL)
        }
    }
}
