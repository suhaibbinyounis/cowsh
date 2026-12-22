import SwiftUI

struct SettingsView: View {
    @ObservedObject var store: CowshStore
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        TabView {
            generalTab
                .tabItem { Label("General", systemImage: "gearshape") }

            toolsTab
                .tabItem { Label("Tools", systemImage: "terminal") }

            updatesTab
                .tabItem { Label("Updates", systemImage: "arrow.triangle.2.circlepath") }
        }
        .padding(20)
        .frame(width: 480, height: 340)
    }

    private var generalTab: some View {
        Form {
            Toggle(
                "Launch Cowsh at login",
                isOn: Binding(
                    get: { store.launchAtLogin },
                    set: { store.setLaunchAtLogin($0) }
                )
            )

            Toggle("Show Cowsh in Dock & Cmd-Tab switcher", isOn: $store.showDockIcon)
            Text("Turn off to run Cowsh purely as a Menu Bar utility.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Toggle("Desktop notifications when background jobs finish", isOn: $store.notificationsEnabled)

            Picker("Telemetry refresh interval", selection: $store.telemetryIntervalSeconds) {
                Text("1 second (high precision)").tag(1.0)
                Text("3 seconds (recommended)").tag(3.0)
                Text("5 seconds (low overhead)").tag(5.0)
                Text("10 seconds (battery saver)").tag(10.0)
            }

            Stepper(
                "Default warm pool workers: \(store.defaultPoolSize)",
                value: $store.defaultPoolSize,
                in: 1...8
            )

            Divider()

            HStack {
                Text("Setup Wizard")
                Spacer()
                Button("Re-open Onboarding Wizard") {
                    store.onboardingDismissed = false
                    store.showOnboardingSheet = true
                    openWindow(id: "control-center")
                    NSApp.activate(ignoringOtherApps: true)
                }
            }
        }
        .formStyle(.grouped)
    }

    private var toolsTab: some View {
        Form {
            Picker("Preferred Terminal", selection: $store.preferredTerminal) {
                ForEach(PreferredTerminal.allCases) { term in
                    Text(term.isInstalled ? term.displayName : "\(term.displayName) (not installed)")
                        .tag(term)
                }
            }
            Text("Used for 'Open Shell', 'Open Shell With...', and terminal updates.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Picker("Preferred Remote IDE", selection: $store.preferredEditor) {
                ForEach(PreferredEditor.allCases) { editor in
                    Text(editor.displayName).tag(editor)
                }
            }
            Text("Default editor when launching new IDE SSH sessions.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Divider()

            LabeledContent("CLI Binary") {
                Text(store.cowshPath ?? "Not found")
                    .font(.caption.monospaced())
                    .foregroundStyle(store.cowshPath == nil ? .red : .secondary)
                    .textSelection(.enabled)
            }

            LabeledContent("Data Directory") {
                HStack(spacing: 8) {
                    Text(store.cowshHome.path)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Button("Reveal") { store.revealStoreInFinder() }
                        .controlSize(.small)
                }
            }
        }
        .formStyle(.grouped)
    }

    private var updatesTab: some View {
        Form {
            Toggle("Automatically check for cowsh CLI updates", isOn: $store.autoCheckUpdates)
            Toggle("Automatically install CLI updates when available", isOn: $store.autoInstallUpdates)
                .disabled(!store.autoCheckUpdates)

            Divider()

            LabeledContent("Installed CLI") {
                Text(store.cowshVersion)
                    .font(.callout.monospaced())
            }

            if let checked = store.lastUpdateCheck {
                LabeledContent("Last checked") {
                    Text(checked, style: .relative)
                        .foregroundStyle(.secondary)
                }
            }

            HStack(spacing: 10) {
                Button("Check for Updates") {
                    Task { await store.checkForUpdates(silent: false, allowAutoInstall: false) }
                }
                .disabled(store.updateStatus == .checking)

                Button("Update CLI Now") {
                    Task { await store.updateCowsh(refresh: false) }
                }
                .disabled(store.isJobRunning(key: "cowsh:update"))

                Button("Update Cowsh.app") {
                    store.updateAppBundle()
                }
                .help("Opens GitHub Releases to download the latest Cowsh.app")
            }
        }
        .formStyle(.grouped)
    }
}
