import Cocoa
import FlutterMacOS
import ServiceManagement

class MainFlutterWindow: NSWindow {
  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    DeskTexturePlugin.register(with: flutterViewController.registrar(forPlugin: "DeskTexture"))
    let startup = FlutterMethodChannel(
      name: "desk/login-startup", binaryMessenger: flutterViewController.engine.binaryMessenger)
    startup.setMethodCallHandler { call, result in
      let app = SMAppService.mainApp
      do {
        switch call.method {
        case "status": break
        case "enable":
          // On a fresh macOS install the login item may not have a
          // ServiceManagement record yet. Only an explicit click creates it.
          if app.status == .notRegistered || app.status == .notFound {
            try app.register()
          }
        case "disable":
          if app.status == .enabled || app.status == .requiresApproval { try app.unregister() }
        case "openSettings": SMAppService.openSystemSettingsLoginItems()
        default:
          result(FlutterMethodNotImplemented)
          return
        }
      } catch {
        // A previously revoked login item can require user approval even if
        // register() reports a launch denial. Never retry on the user's behalf.
        if call.method != "enable" || app.status != .requiresApproval {
          result(FlutterError(code: "loginItem", message: "Login item change failed", details: nil))
          return
        }
      }
      switch app.status {
      case .notRegistered: result("disabled")
      case .enabled: result("enabled")
      case .requiresApproval: result("pending")
      case .notFound: result(call.method == "enable" ? "unavailable" : "disabled")
      @unknown default: result("unavailable")
      }
    }

    super.awakeFromNib()
  }
}
