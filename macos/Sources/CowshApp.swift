import AppKit
import SwiftUI

final class CowshAppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        let showDock = UserDefaults.standard.object(forKey: "cowsh.showDockIcon") as? Bool ?? true
        NSApp.setActivationPolicy(showDock ? .regular : .accessory)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // Keep running in the menu bar when the Control Center window is closed
        false
    }

    func applicationWillTerminate(_ notification: Notification) {
        ProcessRunner.terminateAllActive()
    }
}

@main
struct CowshApp: App {
    @NSApplicationDelegateAdaptor(CowshAppDelegate.self) private var appDelegate
    @StateObject private var store = CowshStore()

    var body: some Scene {
        Window("Cowsh Control Center", id: "control-center") {
            ControlCenterView(store: store)
        }
        .defaultSize(width: 980, height: 660)
        .commands {
            CommandMenu("Navigate") {
                ForEach(SidebarTab.allCases) { tab in
                    Button(tab.rawValue) {
                        store.selectedTabRequest = tab
                    }
                    .keyboardShortcut(KeyEquivalent(Character("\(tab.shortcutNumber)")), modifiers: .command)
                }

                Divider()

                Button("Command Palette...") {
                    store.showCommandPalette = true
                }
                .keyboardShortcut("k", modifiers: .command)

                Button("Refresh Now") {
                    Task { await store.refresh() }
                }
                .keyboardShortcut("r", modifiers: .command)

                Button("Open Default Linux Shell") {
                    store.openShell()
                }
                .keyboardShortcut("t", modifiers: [.command, .shift])
            }
        }

        Settings {
            SettingsView(store: store)
        }

        MenuBarExtra {
            MenuBarView(store: store)
        } label: {
            Image(systemName: (store.activePoolCount > 0 || !store.runningProcesses.isEmpty) ? "terminal.fill" : "terminal")
        }
        .menuBarExtraStyle(.window)
    }
}
