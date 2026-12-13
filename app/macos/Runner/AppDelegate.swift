import Cocoa
import FlutterMacOS

@main
class AppDelegate: FlutterAppDelegate {
  override func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    return false
  }

  override func applicationDidFinishLaunching(_ notification: Notification) {
    super.applicationDidFinishLaunching(notification)
    mainFlutterWindow?.title = "Desk"
    // Only a system login launch starts in the menu bar. A Finder launch
    // should always give the user a window, even with auto-start enabled.
    if let event = NSAppleEventManager.shared().currentAppleEvent,
       event.eventID == kAEOpenApplication,
       event.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
        || event.paramDescriptor(forKeyword: keyAELaunchedAsLogInItem) != nil {
      mainFlutterWindow?.orderOut(nil)
    }
  }

  override func applicationShouldHandleReopen(
    _ sender: NSApplication, hasVisibleWindows flag: Bool
  ) -> Bool {
    (mainFlutterWindow as? MainFlutterWindow)?.showDesk()
    return false
  }

  override func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool {
    return true
  }
}
