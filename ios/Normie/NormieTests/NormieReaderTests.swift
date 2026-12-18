import UIKit
import WebKit
import XCTest
@testable import Normie

@MainActor
final class NormieReaderTests: XCTestCase {
    private func activeRuneView() throws -> UIView {
        let deadline = Date().addingTimeInterval(5.0)
        while Date() < deadline {
            if let view = ReaderSelftestHost.activeRuneView() {
                return view
            }
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
        throw XCTSkip("RuneViewController key window did not appear")
    }

    private func pumpMain(seconds: TimeInterval) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
    }

    private func findWebViews(in root: UIView) -> [WKWebView] {
        var result: [WKWebView] = []
        if let wv = root as? WKWebView {
            result.append(wv)
        }
        for sub in root.subviews {
            result.append(contentsOf: findWebViews(in: sub))
        }
        return result
    }

    private func findRuneScrollToTopSentinels(in root: UIView) -> [UIScrollView] {
        var result: [UIScrollView] = []
        if let sv = root as? UIScrollView {
            let className = NSStringFromClass(type(of: sv))
            if className == "RuneIosScrollToTopView" || className.hasSuffix(".RuneIosScrollToTopView") {
                result.append(sv)
            }
        }
        for sub in root.subviews {
            result.append(contentsOf: findRuneScrollToTopSentinels(in: sub))
        }
        return result
    }

    private func isVisibleInWindow(_ view: UIView) -> Bool {
        var cur: UIView? = view
        while let v = cur {
            if v.isHidden || v.alpha <= 0.01 {
                return false
            }
            cur = v.superview
        }
        return view.window != nil
    }

    private func waitForVisibleWebView(in root: UIView, timeout: TimeInterval = 15.0) throws -> WKWebView {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let wv = findWebViews(in: root).first(where: { isVisibleInWindow($0) && !$0.isLoading }) {
                return wv
            }
            pumpMain(seconds: 0.05)
        }
        XCTFail("Timed out waiting for visible WKWebView in RuneView hierarchy")
        throw NSError(domain: "NormieReaderTests", code: 1)
    }

    private func evalClientJS(_ webView: WKWebView, _ js: String) throws -> Any? {
        var done = false
        var output: Any?
        var evalErr: Error?
        webView.evaluateJavaScript(js, in: nil, in: .defaultClient) { result in
            switch result {
            case .success(let val):
                output = val
            case .failure(let err):
                evalErr = err
            }
            done = true
        }
        let deadline = Date().addingTimeInterval(3.0)
        while !done && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        XCTAssertTrue(done, "evaluateJavaScript timed out for: \(js)")
        if let evalErr {
            throw evalErr
        }
        return output
    }

    private func waitUntil(_ timeout: TimeInterval = 3.0, condition: () throws -> Bool) rethrows -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if try condition() {
                return true
            }
            pumpMain(seconds: 0.05)
        }
        return try condition()
    }

    override func tearDown() {
        _ = ReaderSelftestHost.setMoreSheet(false)
        _ = ReaderSelftestHost.closeReader()
        pumpMain(seconds: 0.1)
        super.tearDown()
    }

    func testReaderLoadsSanitizedHtmlMobileViewportPinchZoomAndCsp() throws {
        let runeView = try activeRuneView()
        pumpMain(seconds: 0.3)
        XCTAssertTrue(ReaderSelftestHost.openFirstThread())
        let webView = try waitForVisibleWebView(in: runeView)

        let ready = try waitUntil {
            let count = try self.evalClientJS(
                webView,
                "[...document.querySelectorAll('.html')].filter(h => !!h.shadowRoot).length"
            ) as? Int
            return (count ?? 0) >= 1
        }
        XCTAssertTrue(ready, "Shadow DOM roots did not mount inside WKWebView")

        XCTAssertFalse(
            webView.configuration.defaultWebpagePreferences.allowsContentJavaScript,
            "WKWebView must disable arbitrary page JavaScript"
        )
        XCTAssertTrue(webView.scrollView.isScrollEnabled)
        XCTAssertTrue(webView.scrollView.bounces)
        XCTAssertFalse(webView.allowsBackForwardNavigationGestures)

        let jsonStr = try evalClientJS(
            webView,
            """
            (() => {
              const vp = document.querySelector('meta[name="viewport"]')?.content || '';
              const csp = document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.content || '';
              const root = document.querySelector('.html')?.shadowRoot;
              const imgs = root ? [...root.querySelectorAll('img')] : [];
              const loadedDataImg = imgs.some(i => i.src.startsWith('data:image/png') && i.naturalWidth > 0);
              return JSON.stringify({
                viewport: vp,
                csp: csp,
                shadowCount: document.querySelectorAll('.html').length,
                mountedCount: [...document.querySelectorAll('.html')].filter(h => !!h.shadowRoot).length,
                loadedDataImg: loadedDataImg
              });
            })()
            """
        ) as? String

        let data = try XCTUnwrap(jsonStr?.data(using: .utf8))
        let info = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let viewport = info["viewport"] as? String ?? ""
        let csp = info["csp"] as? String ?? ""
        XCTAssertTrue(viewport.contains("width=device-width"), "Missing mobile viewport: \(viewport)")
        XCTAssertTrue(viewport.contains("initial-scale=1.0"), "Missing initial-scale=1.0: \(viewport)")
        XCTAssertFalse(viewport.contains("user-scalable=no"), "Viewport must allow pinch-zoom")
        XCTAssertFalse(csp.contains("https:"), "Default CSP must block remote images: \(csp)")
        XCTAssertEqual(info["loadedDataImg"] as? Bool, true)
    }

    func testReaderScrollsToTopConflictPreventionAndModalRestore() throws {
        let runeView = try activeRuneView()
        XCTAssertTrue(ReaderSelftestHost.openFirstThread())
        let webView = try waitForVisibleWebView(in: runeView)

        let sentinels = findRuneScrollToTopSentinels(in: runeView)
        XCTAssertFalse(sentinels.isEmpty, "Expected RuneIosScrollToTopView sentinel in RuneView")

        let activeArmed = waitUntil {
            webView.scrollView.scrollsToTop && sentinels.allSatisfy { !$0.scrollsToTop }
        }
        XCTAssertTrue(
            activeArmed,
            "When Reader WKWebView is visible, webView.scrollView.scrollsToTop must be true and RuneIosScrollToTopView.scrollsToTop must be false"
        )

        // Ensure scrollable height, wait for WebKit layout, and scroll down.
        _ = try evalClientJS(webView, "document.body.style.minHeight = '2400px'; 'ok'")
        let tallEnough = waitUntil(3.0) {
            webView.scrollView.contentSize.height >= 2000.0
        }
        XCTAssertTrue(
            tallEnough,
            "WKWebView contentSize.height did not grow to 2400px: \(webView.scrollView.contentSize.height)"
        )
        webView.scrollView.setContentOffset(CGPoint(x: 0, y: 320), animated: false)
        let didScrollDown = waitUntil(1.0) {
            webView.scrollView.contentOffset.y > 200.0
        }
        XCTAssertTrue(
            didScrollDown,
            "Expected scrolled contentOffset.y > 200, got \(webView.scrollView.contentOffset.y)"
        )

        // Trigger UIKit status-bar tap scroll-to-top on the active scroll view.
        let singleScrollSel = NSSelectorFromString("_scrollToTopIfPossible:")
        if webView.scrollView.responds(to: singleScrollSel) {
            _ = webView.scrollView.perform(singleScrollSel, with: NSNumber(value: false))
        }
        let scrolledTop = waitUntil(2.0) {
            webView.scrollView.contentOffset.y <= 1.0
        }
        XCTAssertTrue(
            scrolledTop,
            "Status-bar scroll-to-top must scroll WKWebView to y==0, got \(webView.scrollView.contentOffset.y)"
        )

        // Opening More sheet hides WKWebView and restores RuneIosScrollToTopView.scrollsToTop = true.
        XCTAssertTrue(ReaderSelftestHost.setMoreSheet(true))
        let modalRestored = waitUntil {
            !webView.scrollView.scrollsToTop && sentinels.allSatisfy { $0.scrollsToTop }
        }
        XCTAssertTrue(modalRestored, "Modal sheet above Reader must restore RuneIosScrollToTopView.scrollsToTop = true")

        // Dismissing More sheet re-arms WKWebView.scrollView.scrollsToTop.
        XCTAssertTrue(ReaderSelftestHost.setMoreSheet(false))
        let rearmed = waitUntil {
            webView.scrollView.scrollsToTop && sentinels.allSatisfy { !$0.scrollsToTop }
        }
        XCTAssertTrue(rearmed, "Dismissing modal sheet must re-arm WKWebView.scrollView.scrollsToTop")

        // Closing Reader restores RuneIosScrollToTopView.scrollsToTop = true.
        XCTAssertTrue(ReaderSelftestHost.closeReader())
        let closedRestored = waitUntil {
            !webView.scrollView.scrollsToTop && sentinels.allSatisfy { $0.scrollsToTop }
        }
        XCTAssertTrue(closedRestored, "Closing Reader must restore RuneIosScrollToTopView.scrollsToTop = true")
    }

    func testReaderRemoteImageToggleAndDynamicThemeCssUpdate() throws {
        let runeView = try activeRuneView()
        XCTAssertTrue(ReaderSelftestHost.openFirstThread())
        let webView = try waitForVisibleWebView(in: runeView)

        // 1. Unlock remote images -> CSP must update to allow https: and http:.
        XCTAssertTrue(ReaderSelftestHost.loadImages())
        let imagesUnlocked = try waitUntil {
            let csp = try self.evalClientJS(
                webView,
                "document.querySelector('meta[http-equiv=\"Content-Security-Policy\"]')?.content || ''"
            ) as? String ?? ""
            return csp.contains("https:") && csp.contains("http:")
        }
        XCTAssertTrue(imagesUnlocked, "load_reader_images did not unlock remote images in WKWebView CSP")

        // 2. Switch Theme to Dracula (dark) and then Normie Light (light) -> CSS updates dynamically.
        XCTAssertTrue(ReaderSelftestHost.setTheme("dracula", dark: true))
        let draculaApplied = try waitUntil {
            let info = try self.evalClientJS(
                webView,
                "getComputedStyle(document.documentElement).colorScheme + '|' + getComputedStyle(document.body).backgroundColor"
            ) as? String ?? ""
            return info.hasPrefix("dark|") && info.contains("40, 42, 54")
        }
        XCTAssertTrue(draculaApplied, "Dracula dark theme CSS was not applied to WKWebView")

        XCTAssertTrue(ReaderSelftestHost.setTheme("normie-light", dark: false))
        let lightApplied = try waitUntil {
            let info = try self.evalClientJS(
                webView,
                "getComputedStyle(document.documentElement).colorScheme + '|' + getComputedStyle(document.body).backgroundColor"
            ) as? String ?? ""
            return info.hasPrefix("light|") && !info.contains("40, 42, 54")
        }
        XCTAssertTrue(lightApplied, "Normie Light theme CSS was not applied to WKWebView")
    }

    func testBackgroundRefreshTaskRegisteredAndNotificationTapDeepLinksToReader() throws {
        let appDelegate = try XCTUnwrap(UIApplication.shared.delegate as? AppDelegate)
        XCTAssertTrue(
            appDelegate.bgRefreshRegistered,
            "BGTaskScheduler must register dev.normie.app.refresh before didFinishLaunchingWithOptions returns"
        )

        let runeView = try activeRuneView()
        pumpMain(seconds: 0.2)
        XCTAssertTrue(ReaderSelftestHost.tapNthNotification(1))
        let webView = try waitForVisibleWebView(in: runeView)

        let ready = try waitUntil {
            let count = try self.evalClientJS(
                webView,
                "document.querySelectorAll('article[data-message-id]').length"
            ) as? Int
            return (count ?? 0) >= 1
        }
        XCTAssertTrue(ready, "Notification tap deep-link did not render Thread in WKWebView Reader")
    }
}
