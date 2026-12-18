import AuthenticationServices
import Foundation
import NormieCoreBinary
import UIKit

@MainActor
final class GoogleOAuthPresenter: NSObject, ASWebAuthenticationPresentationContextProviding {
    static let shared = GoogleOAuthPresenter()

    weak var anchorWindow: UIWindow?
    private var currentSession: ASWebAuthenticationSession?

    func register() {
        normie_ios_register_oauth_handler { authURLPtr, schemePtr in
            let authURL = authURLPtr.map { String(cString: $0) }
            let scheme = schemePtr.map { String(cString: $0) }
            DispatchQueue.main.async {
                guard let authURL, let scheme else {
                    "Missing Google OAuth URL or callback scheme.".withCString { errCStr in
                        normie_ios_complete_gmail_oauth(nil, errCStr)
                    }
                    return
                }
                GoogleOAuthPresenter.shared.present(authURLString: authURL, callbackScheme: scheme)
            }
        }
    }

    func present(authURLString: String, callbackScheme: String) {
        currentSession?.cancel()
        currentSession = nil

        guard let url = URL(string: authURLString), !callbackScheme.isEmpty else {
            "Invalid Google OAuth authorization URL or callback scheme.".withCString { errCStr in
                normie_ios_complete_gmail_oauth(nil, errCStr)
            }
            return
        }

        let session = ASWebAuthenticationSession(
            url: url,
            callbackURLScheme: callbackScheme
        ) { [weak self] callbackURL, error in
            Task { @MainActor in
                self?.handleCompletion(callbackURL: callbackURL, error: error)
            }
        }
        session.presentationContextProvider = self
        session.prefersEphemeralWebBrowserSession = false
        currentSession = session

        if !session.start() {
            currentSession = nil
            "Could not start Google sign-in session.".withCString { errCStr in
                normie_ios_complete_gmail_oauth(nil, errCStr)
            }
        }
    }

    private func handleCompletion(callbackURL: URL?, error: Error?) {
        currentSession = nil
        if let callbackURL {
            callbackURL.absoluteString.withCString { urlCStr in
                normie_ios_complete_gmail_oauth(urlCStr, nil)
            }
            return
        }

        let message: String
        if let nsError = error as NSError?,
           nsError.domain == ASWebAuthenticationSessionErrorDomain,
           nsError.code == ASWebAuthenticationSessionError.canceledLogin.rawValue
        {
            message = "Google sign-in was cancelled."
        } else if let error {
            message = error.localizedDescription
        } else {
            message = "Google sign-in did not complete."
        }
        message.withCString { errCStr in
            normie_ios_complete_gmail_oauth(nil, errCStr)
        }
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        if let anchorWindow {
            return anchorWindow
        }
        for scene in UIApplication.shared.connectedScenes {
            guard let windowScene = scene as? UIWindowScene else { continue }
            if let keyWindow = windowScene.windows.first(where: \.isKeyWindow) {
                return keyWindow
            }
            if let first = windowScene.windows.first {
                return first
            }
        }
        return ASPresentationAnchor()
    }
}
