import Network
import NormieCoreBinary
import RuneView
import UIKit

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private(set) var runeViewController: RuneViewController?
    private var pathMonitor: NWPathMonitor?
    private let monitorQueue = DispatchQueue(label: "dev.normie.app.networkMonitor")
    private var didEnterBackground = false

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
        GoogleOAuthPresenter.shared.anchorWindow = window
        window.makeKeyAndVisible()

        startNetworkMonitor()

        for urlContext in connectionOptions.urlContexts {
            RuneViewHandle.openURL(urlContext.url)
        }
        if let activity = connectionOptions.userActivities.first,
           let webpageURL = activity.webpageURL
        {
            RuneViewHandle.openURL(webpageURL)
        }
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        pathMonitor?.cancel()
        pathMonitor = nil
    }

    func sceneDidEnterBackground(_ scene: UIScene) {
        didEnterBackground = true
        var bgTask: UIBackgroundTaskIdentifier = .invalid
        bgTask = UIApplication.shared.beginBackgroundTask(withName: "dev.normie.pauseSync") {
            if bgTask != .invalid {
                UIApplication.shared.endBackgroundTask(bgTask)
                bgTask = .invalid
            }
        }
        normie_ios_scene_did_enter_background()
        (UIApplication.shared.delegate as? AppDelegate)?.scheduleAppRefresh()
        if bgTask != .invalid {
            UIApplication.shared.endBackgroundTask(bgTask)
            bgTask = .invalid
        }
    }

    func sceneWillEnterForeground(_ scene: UIScene) {
        guard didEnterBackground else { return }
        didEnterBackground = false
        normie_ios_scene_will_enter_foreground()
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

    private func startNetworkMonitor() {
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { path in
            normie_ios_set_network_offline(path.status != .satisfied)
        }
        monitor.start(queue: monitorQueue)
        self.pathMonitor = monitor
    }
}
