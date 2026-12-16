import Cocoa
import FlutterMacOS

@main
class AppDelegate: FlutterAppDelegate {
    #if ZHIDIE_DESK_RELEASE
    // launchd has no WindowServer session. Dispatch before AppKit loads MainMenu.xib.
    static func main() {
        if let command = CommandLine.arguments.dropFirst().first,
           ["--lan-service", "--lan-service-check", "--lan-service-swap"].contains(command) {
            _ = rustdesk_core_main()
            exit(EXIT_FAILURE)
        }
        _ = NSApplicationMain(CommandLine.argc, CommandLine.unsafeArgv)
    }
    #endif

    var launched = false;
  override func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
      dummy_method_to_enforce_bundling()
    // https://github.com/leanflutter/window_manager/issues/214
    return false
  }
    
    override func applicationShouldOpenUntitledFile(_ sender: NSApplication) -> Bool {
        if (launched) {
            handle_applicationShouldOpenUntitledFile();
        }
        return true
    }
    
    override func applicationDidFinishLaunching(_ aNotification: Notification) {
        launched = true;
        NSApplication.shared.activate(ignoringOtherApps: true);
    }
}
