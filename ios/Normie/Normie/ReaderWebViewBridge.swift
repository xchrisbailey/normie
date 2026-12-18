import Foundation
import NormieCoreBinary
import QuickLook
import SafariServices
import UIKit
import WebKit

private final class WeakScrollView {
    weak var view: UIScrollView?

    init(_ view: UIScrollView) {
        self.view = view
    }
}

/// Thin UIKit/WebKit bridge hosting a hardened `WKWebView` inside Rune's `NativeView`
/// (`RuneIosNativeViewContainer`) and mediating status-bar `scrollsToTop`, left-edge swipe back,
/// safe link opening, and attachment preview/share.
final class ReaderWebViewBridge: NSObject, WKScriptMessageHandler, WKNavigationDelegate, WKUIDelegate {
    private static let runeScrollToTopClassName = "RuneIosScrollToTopView"

    let ctxId: UInt64
    weak var container: UIView?
    let webView: WKWebView
    private let userContentController: WKUserContentController
    private var allowInitialLoad = false
    private var scrollsToTopActive = false
    private var disabledHostScrollViews: [WeakScrollView] = []

    static func registerWithRust() {
        let webViewOps = NormieIosWebViewOps(
            attach: { containerPtr, ctxId in
                guard let containerPtr else { return nil }
                let container = Unmanaged<UIView>.fromOpaque(containerPtr).takeUnretainedValue()
                let bridge = ReaderWebViewBridge(container: container, ctxId: ctxId)
                return Unmanaged.passRetained(bridge).toOpaque()
            },
            load_html: { bridgePtr, htmlPtr in
                guard let bridgePtr, let htmlPtr else { return }
                let bridge = Unmanaged<ReaderWebViewBridge>.fromOpaque(bridgePtr).takeUnretainedValue()
                bridge.loadHTML(String(cString: htmlPtr))
            },
            scroll_page: { bridgePtr, direction in
                guard let bridgePtr else { return }
                let bridge = Unmanaged<ReaderWebViewBridge>.fromOpaque(bridgePtr).takeUnretainedValue()
                bridge.scrollPage(direction)
            },
            resign_focus: { bridgePtr in
                guard let bridgePtr else { return }
                let bridge = Unmanaged<ReaderWebViewBridge>.fromOpaque(bridgePtr).takeUnretainedValue()
                bridge.resignFocus()
            },
            set_scrolls_to_top: { bridgePtr, active in
                guard let bridgePtr else { return }
                let bridge = Unmanaged<ReaderWebViewBridge>.fromOpaque(bridgePtr).takeUnretainedValue()
                bridge.setScrollsToTop(active: active)
            },
            destroy: { bridgePtr in
                guard let bridgePtr else { return }
                let bridge = Unmanaged<ReaderWebViewBridge>.fromOpaque(bridgePtr).takeRetainedValue()
                bridge.destroy()
            }
        )
        normie_ios_register_webview_ops(webViewOps)

        let attachmentOps = NormieIosAttachmentOps(
            preview_file: { pathPtr in
                guard let pathPtr else { return false }
                return ReaderAttachmentPresenter.shared.preview(path: String(cString: pathPtr))
            },
            share_file: { pathPtr in
                guard let pathPtr else { return false }
                return ReaderAttachmentPresenter.shared.share(path: String(cString: pathPtr))
            }
        )
        normie_ios_register_attachment_ops(attachmentOps)
    }

    init(container: UIView, ctxId: UInt64) {
        self.ctxId = ctxId
        self.container = container

        let prefs = WKWebpagePreferences()
        prefs.allowsContentJavaScript = false

        let config = WKWebViewConfiguration()
        config.defaultWebpagePreferences = prefs
        config.websiteDataStore = .nonPersistent()

        let ucc = WKUserContentController()
        if let jsPtr = normie_ios_reader_user_bridge_js() {
            let source = String(cString: jsPtr)
            let userScript = WKUserScript(
                source: source,
                injectionTime: .atDocumentEnd,
                forMainFrameOnly: true,
                in: .defaultClient
            )
            ucc.addUserScript(userScript)
        }
        config.userContentController = ucc
        self.userContentController = ucc

        let webView = WKWebView(frame: container.bounds, configuration: config)
        webView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        webView.isOpaque = false
        webView.backgroundColor = .clear
        webView.allowsBackForwardNavigationGestures = false
        webView.scrollView.backgroundColor = .clear
        webView.scrollView.bounces = true
        webView.scrollView.alwaysBounceVertical = true
        webView.scrollView.scrollsToTop = false
        self.webView = webView

        super.init()

        ucc.add(self, contentWorld: .defaultClient, name: "normie")
        webView.navigationDelegate = self
        webView.uiDelegate = self

        let edgePan = UIScreenEdgePanGestureRecognizer(
            target: self,
            action: #selector(handleLeftEdgePan(_:))
        )
        edgePan.edges = .left
        webView.addGestureRecognizer(edgePan)
        webView.scrollView.panGestureRecognizer.require(toFail: edgePan)

        container.addSubview(webView)
    }

    func loadHTML(_ html: String) {
        allowInitialLoad = true
        webView.loadHTMLString(html, baseURL: URL(string: "about:blank"))
    }

    func scrollPage(_ direction: Int32) {
        let sign = direction < 0 ? -1 : 1
        let js = "window.scrollBy({ top: (\(sign)) * window.innerHeight * 0.85, behavior: 'smooth' });"
        webView.evaluateJavaScript(js, in: nil, in: .defaultClient)
    }

    func resignFocus() {
        setScrollsToTop(active: false)
        if webView.isFirstResponder {
            webView.resignFirstResponder()
        }
        webView.window?.endEditing(true)
    }

    /// Prevents dual-scrollView status-bar `scrollsToTop` conflict between `WKWebView.scrollView`
    /// and Rune's `RuneIosScrollToTopView` sentinel (or any other host `UIScrollView`): only one
    /// may have `scrollsToTop == true` inside the active `UIWindow` at a time.
    func setScrollsToTop(active: Bool) {
        scrollsToTopActive = active
        webView.scrollView.scrollsToTop = active
        let rootView = webView.window ?? container?.window ?? topRootSuperview(of: container ?? webView)
        if active {
            if let rootView {
                for sv in findHostScrollViewsToDisable(in: rootView) {
                    if !disabledHostScrollViews.contains(where: { $0.view === sv }) {
                        disabledHostScrollViews.append(WeakScrollView(sv))
                    }
                    sv.scrollsToTop = false
                }
            }
        } else {
            for entry in disabledHostScrollViews {
                entry.view?.scrollsToTop = true
            }
            disabledHostScrollViews.removeAll()
            if let rootView {
                for sentinel in findRuneScrollToTopViews(in: rootView) {
                    sentinel.scrollsToTop = true
                }
            }
        }
    }

    func destroy() {
        setScrollsToTop(active: false)
        userContentController.removeScriptMessageHandler(forName: "normie", contentWorld: .defaultClient)
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.removeFromSuperview()
    }

    @objc private func handleLeftEdgePan(_ recognizer: UIScreenEdgePanGestureRecognizer) {
        if recognizer.state == .ended {
            let tx = recognizer.translation(in: webView).x
            let vx = recognizer.velocity(in: webView).x
            if tx >= 56.0 || vx >= 350.0 {
                normie_ios_webview_on_edge_back(ctxId)
            }
        }
    }

    // MARK: - WKScriptMessageHandler

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage
    ) {
        guard let json = message.body as? String else { return }
        json.withCString { cstr in
            normie_ios_webview_on_message(ctxId, cstr)
        }
    }

    // MARK: - WKNavigationDelegate

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        let urlStr = navigationAction.request.url?.absoluteString ?? ""
        let isInitial = allowInitialLoad && navigationAction.navigationType == .other
        let decision = urlStr.withCString { normie_ios_classify_url($0, isInitial) }
        switch decision {
        case NormieIosUrlActionAllowInitialAboutBlank:
            allowInitialLoad = false
            decisionHandler(.allow)
        case NormieIosUrlActionOpenExternally:
            decisionHandler(.cancel)
            openExternalURL(urlStr)
        default:
            decisionHandler(.cancel)
        }
    }

    // MARK: - WKUIDelegate

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        let urlStr = navigationAction.request.url?.absoluteString ?? ""
        let decision = urlStr.withCString { normie_ios_classify_url($0, false) }
        if decision == NormieIosUrlActionOpenExternally {
            openExternalURL(urlStr)
        }
        return nil
    }

    private func openExternalURL(_ urlStr: String) {
        if let url = URL(string: urlStr),
           let scheme = url.scheme?.lowercased(),
           scheme == "http" || scheme == "https",
           let presenter = Self.topViewController(startingFrom: webView.window)
        {
            let safari = SFSafariViewController(url: url)
            presenter.present(safari, animated: true)
            return
        }
        urlStr.withCString { cstr in
            normie_ios_webview_on_open_url(ctxId, cstr)
        }
    }

    // MARK: - Helpers

    private func topRootSuperview(of view: UIView) -> UIView? {
        var cur: UIView = view
        while let sup = cur.superview {
            cur = sup
        }
        return cur
    }

    private static func isRuneScrollToTopView(_ sv: UIScrollView) -> Bool {
        let className = NSStringFromClass(type(of: sv))
        return className == runeScrollToTopClassName
            || className.hasSuffix(".\(runeScrollToTopClassName)")
    }

    private func findHostScrollViewsToDisable(in root: UIView) -> [UIScrollView] {
        if root === webView || root.isDescendant(of: webView) {
            return []
        }
        var matches: [UIScrollView] = []
        if let sv = root as? UIScrollView,
           Self.isRuneScrollToTopView(sv) || sv.scrollsToTop
        {
            matches.append(sv)
        }
        for subview in root.subviews {
            matches.append(contentsOf: findHostScrollViewsToDisable(in: subview))
        }
        return matches
    }

    private func findRuneScrollToTopViews(in root: UIView) -> [UIScrollView] {
        if root === webView || root.isDescendant(of: webView) {
            return []
        }
        var matches: [UIScrollView] = []
        if let sv = root as? UIScrollView,
           Self.isRuneScrollToTopView(sv)
        {
            matches.append(sv)
        }
        for subview in root.subviews {
            matches.append(contentsOf: findRuneScrollToTopViews(in: subview))
        }
        return matches
    }

    static func topViewController(startingFrom windowHint: UIWindow? = nil) -> UIViewController? {
        let window: UIWindow? = windowHint ?? UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .flatMap { $0.windows }
            .first { $0.isKeyWindow }
        var top = window?.rootViewController
        while let presented = top?.presentedViewController {
            top = presented
        }
        return top
    }
}

/// Presents native iOS Quick Look preview (`QLPreviewController`) or Share sheet (`UIActivityViewController`)
/// for Reader attachments.
final class ReaderAttachmentPresenter: NSObject, QLPreviewControllerDataSource {
    static let shared = ReaderAttachmentPresenter()
    private var previewURL: URL?

    func preview(path: String) -> Bool {
        let url = URL(fileURLWithPath: path)
        guard FileManager.default.fileExists(atPath: path),
              let presenter = ReaderWebViewBridge.topViewController()
        else {
            return false
        }
        if QLPreviewController.canPreview(url as QLPreviewItem) {
            previewURL = url
            let ql = QLPreviewController()
            ql.dataSource = self
            presenter.present(ql, animated: true)
            return true
        }
        return share(path: path)
    }

    func share(path: String) -> Bool {
        let url = URL(fileURLWithPath: path)
        guard FileManager.default.fileExists(atPath: path),
              let presenter = ReaderWebViewBridge.topViewController()
        else {
            return false
        }
        let activity = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        if let popover = activity.popoverPresentationController {
            popover.sourceView = presenter.view
            popover.sourceRect = CGRect(
                x: presenter.view.bounds.midX,
                y: presenter.view.bounds.midY,
                width: 0,
                height: 0
            )
            popover.permittedArrowDirections = []
        }
        presenter.present(activity, animated: true)
        return true
    }

    func numberOfPreviewItems(in controller: QLPreviewController) -> Int {
        previewURL == nil ? 0 : 1
    }

    func previewController(
        _ controller: QLPreviewController,
        previewItemAt index: Int
    ) -> QLPreviewItem {
        (previewURL ?? URL(fileURLWithPath: "/")) as QLPreviewItem
    }
}

#if DEBUG
/// Internal bridge exposing Reader selftest triggers from the `Normie` host target to `NormieTests`
/// without duplicating the static `NormieCore.xcframework` linkage into the test bundle.
enum ReaderSelftestHost {
    static func openFirstThread() -> Bool {
        normie_ios_selftest_open_first_thread()
    }

    static func closeReader() -> Bool {
        normie_ios_selftest_close_reader()
    }

    static func loadImages() -> Bool {
        normie_ios_selftest_load_images()
    }

    static func setTheme(_ theme: String, dark: Bool) -> Bool {
        theme.withCString { normie_ios_selftest_set_theme($0, dark) }
    }

    static func setMoreSheet(_ open: Bool) -> Bool {
        normie_ios_selftest_set_more_sheet(open)
    }

    static func tapNotification(_ threadKey: String) -> Bool {
        threadKey.withCString { normie_ios_selftest_tap_notification($0) }
    }

    static func tapNthNotification(_ index: Int) -> Bool {
        normie_ios_selftest_tap_nth_notification(UInt(max(0, index)))
    }

    static func scheduleSnoozes(count: Int, firstDueMs: Int64, stepMs: Int64) -> Bool {
        normie_ios_selftest_schedule_snoozes(UInt(max(0, count)), firstDueMs, stepMs)
    }

    static func clearSnoozes() -> Bool {
        normie_ios_selftest_clear_snoozes()
    }

    static func activeRuneView() -> UIView? {
        let window = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .flatMap { $0.windows }
            .first { $0.isKeyWindow }
        return window?.rootViewController?.view
    }
}
#endif
