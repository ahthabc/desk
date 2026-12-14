import Cocoa
import FlutterMacOS
import ServiceManagement

class MainFlutterWindow: NSWindow, NSWindowDelegate {
  private(set) var deskMenu: DeskMenu?

  func windowShouldClose(_ sender: NSWindow) -> Bool {
    // Closing the Flutter window disposes the engine and its device agent.
    // Keep both alive until the user explicitly quits the application.
    sender.orderOut(nil)
    return false
  }

  @objc func showDesk() {
    if isMiniaturized { deminiaturize(nil) }
    makeKeyAndOrderFront(nil)
    NSApp.activate(ignoringOtherApps: true)
  }

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    DeskTexturePlugin.register(with: flutterViewController.registrar(forPlugin: "DeskTexture"))
    let permissions = FlutterMethodChannel(
      name: "desk/permissions", binaryMessenger: flutterViewController.engine.binaryMessenger)
    permissions.setMethodCallHandler { call, result in
      guard call.method == "open", let opened = PrivacyPermission.open(call.arguments) else {
        result(FlutterMethodNotImplemented)
        return
      }
      result(opened)
    }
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
    delegate = self
    deskMenu = DeskMenu(window: self, messenger: flutterViewController.engine.binaryMessenger)
  }
}

// AppKit owns the menu. Flutter owns the authenticated session, all consent
// prompts and device state. The menu never stores credentials or enables access.
@MainActor
final class DeskMenu: NSObject {
  private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
  private let channel: FlutterMethodChannel
  private weak var window: MainFlutterWindow?
  let menu = NSMenu()
  private let status = NSMenuItem()
  private let mode = NSMenuItem()
  private let settings = NSMenuItem()
  private let stop = NSMenuItem()

  init(window: MainFlutterWindow, messenger: FlutterBinaryMessenger) {
    self.window = window
    channel = FlutterMethodChannel(name: "desk/menu", binaryMessenger: messenger)
    super.init()
    menu.autoenablesItems = false
    status.isEnabled = false
    menu.addItem(status)
    menu.addItem(.separator())
    menu.addItem(withTitle: "打开主窗口", action: #selector(MainFlutterWindow.showDesk),
                 keyEquivalent: "").target = window
    mode.target = self
    mode.action = #selector(changeMode)
    menu.addItem(mode)
    settings.title = "设置…"
    settings.target = self
    settings.action = #selector(openSettings)
    menu.addItem(settings)
    stop.title = "断开并关闭远控"
    stop.target = self
    stop.action = #selector(stopAccess)
    menu.addItem(stop)
    menu.addItem(.separator())
    menu.addItem(withTitle: "退出 Desk", action: #selector(NSApplication.terminate(_:)),
                 keyEquivalent: "q").target = NSApp
    item.menu = menu
    update(nil)
    channel.setMethodCallHandler { [weak self] call, result in
      guard call.method == "status" else {
        result(FlutterMethodNotImplemented)
        return
      }
      self?.update(call.arguments as? [String: Any])
      result(nil)
    }
  }

  func update(_ state: [String: Any]?) {
    let online = state?["online"] as? Bool == true
    let visitor = state?["visitor"] as? String
    let canChange = state?["canChange"] as? Bool == true
    let viewing = state?["viewing"] as? Bool == true
    let label = state == nil ? "未登录" : (online ? "在线" : "离线")
    status.title = visitor.map { "正在远程访问本机 · " + $0 } ?? "Desk · " + label
    let symbol = visitor != nil ? "person.crop.rectangle" : (online ? "desktopcomputer" : "power")
    if let button = item.button {
      button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: "Desk")
      button.imagePosition = .imageLeading
      button.title = visitor == nil ? " Desk" : " Desk · 远程访问中"
      button.toolTip = status.title
      button.setAccessibilityLabel(status.title)
    }
    mode.isHidden = state == nil
    mode.title = "远控模式 · " + (state?["mode"] as? String ?? "禁止远控") + "…"
    mode.isEnabled = canChange && !viewing && visitor == nil
    settings.isEnabled = state != nil && !viewing
    stop.isHidden = visitor == nil
    stop.isEnabled = canChange && visitor != nil
  }

  @objc private func changeMode() {
    window?.showDesk()
    channel.invokeMethod("mode", arguments: nil)
  }

  @objc private func openSettings() {
    window?.showDesk()
    channel.invokeMethod("settings", arguments: nil)
  }

  @objc private func stopAccess() {
    channel.invokeMethod("stop", arguments: nil)
  }
}

/// A privacy permission that only the user can grant, in System Settings.
enum PrivacyPermission: String {
  case screenRecording, accessibility

  var pane: URL {
    let anchor = self == .screenRecording ? "Privacy_ScreenCapture" : "Privacy_Accessibility"
    return URL(string: "x-apple.systempreferences:com.apple.preference.security?" + anchor)!
  }

  /// macOS lists an app in a pane, switched off, only once the app has asked.
  func request() {
    switch self {
    case .screenRecording: _ = CGRequestScreenCaptureAccess()
    // Not AXIsProcessTrustedWithOptions: the App Sandbox drops that prompt and
    // never lists the app. Posting events is all the input path needs.
    case .accessibility: _ = CGRequestPostEventAccess()
    }
  }

  /// Asks first, so the app is already listed when its pane opens.
  static func open(
    _ name: Any?, request: (PrivacyPermission) -> Void = { $0.request() },
    show: (URL) -> Bool = { NSWorkspace.shared.open($0) }
  ) -> Bool? {
    guard let name = name as? String, let permission = PrivacyPermission(rawValue: name) else {
      return nil
    }
    request(permission)
    return show(permission.pane)
  }
}
