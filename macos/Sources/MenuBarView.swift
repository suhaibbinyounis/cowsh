import AppKit
import SwiftUI

struct MenuBarView: View {
    @ObservedObject var store: CowshStore
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 11) {
            // Header
            HStack(spacing: 8) {
                Image(systemName: "terminal.fill")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(.tint)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Cowsh")
                        .font(.headline)
                    Text(store.cowshVersion)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                if !store.ideSessions.isEmpty {
                    Text("\(store.ideSessions.count) IDE")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.purple.opacity(0.15), in: Capsule())
                        .foregroundStyle(.purple)
                }
                if store.isRefreshing || !store.activeJobs.isEmpty {
                    ProgressView()
                        .controlSize(.small)
                } else {
                    Button {
                        Task { await store.refresh() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .buttonStyle(.borderless)
                    .help("Refresh now")
                }
            }

            if store.isUpdateAvailable, let latest = store.availableUpdateVersion {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.down.circle.fill")
                        .foregroundStyle(.blue)
                    Text("Update \(latest) available")
                        .font(.caption.weight(.medium))
                        .lineLimit(1)
                    Spacer()
                    Button("Update") {
                        Task { await store.updateCowsh(refresh: false) }
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.mini)
                    .disabled(store.isJobRunning(key: "cowsh:update"))
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(Color.blue.opacity(0.1), in: RoundedRectangle(cornerRadius: 7))
            }

            if let firstJob = store.activeJobs.first {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.mini)
                    Text(store.activeJobs.count == 1 ? firstJob.title : "\(firstJob.title) (+\(store.activeJobs.count - 1) more)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.accentColor.opacity(0.08), in: RoundedRectangle(cornerRadius: 6))
            }

            // Live CPU / RAM / Disk 3-pill strip
            HStack(spacing: 6) {
                MetricMiniCard(
                    title: "CPU (Mac)",
                    value: String(format: "%.1f%%", store.cowshMacCpuPercent),
                    subtitle: String(format: "%.1f/%d cores", store.totalCowshCoresUsed, store.hostCoreCount),
                    accent: store.cowshMacCpuPercent > 25 ? .orange : (store.totalCowshCoresUsed > 0.05 ? .green : .secondary)
                )
                MetricMiniCard(
                    title: "Memory",
                    value: ByteFormat.compactMemory(store.effectiveCowshMemoryBytes),
                    subtitle: String(format: "%.1f%% Mac", store.cowshMemorySharePercent),
                    accent: store.effectiveCowshMemoryBytes > 0 ? .green : .secondary
                )
                MetricMiniCard(
                    title: "Disk",
                    value: ByteFormat.file(store.storage.totalAllocatedBytes),
                    subtitle: "\(ByteFormat.file(store.storage.reclaimableBytes)) reclaim",
                    accent: .blue
                )
            }

            // Running Processes Quick Kill
            if !store.runningProcesses.isEmpty {
                Divider()
                VStack(alignment: .leading, spacing: 5) {
                    HStack {
                        Text("Running (\(store.runningProcesses.count))")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.secondary)
                            .textCase(.uppercase)
                        Spacer()
                        Button("Kill All") {
                            Task { await store.killAllCowshProcesses() }
                        }
                        .buttonStyle(.borderless)
                        .font(.caption2)
                        .foregroundStyle(.red)
                    }

                    ForEach(store.runningProcesses.prefix(3)) { proc in
                        HStack(spacing: 6) {
                            Image(systemName: proc.role.systemImage)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .frame(width: 14)
                            Text(proc.summary)
                                .font(.caption)
                                .lineLimit(1)
                            Spacer()
                            Text("\(ByteFormat.compactMemory(proc.rssBytes)) · \(String(format: "%.1fc", proc.coresUsed))")
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(.secondary)
                            Button {
                                Task { await store.killProcess(proc) }
                            } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.borderless)
                            .help("Kill PID \(proc.pid)")
                        }
                    }
                }
            }

            Divider()

            // Quick Actions
            VStack(spacing: 6) {
                Button {
                    Task { await store.cleanMemory() }
                } label: {
                    HStack {
                        Label("Release Memory", systemImage: "memorychip")
                        Spacer()
                        Text(store.activePoolCount > 0 ? ByteFormat.compactMemory(store.totalPoolPhysBytes) : "Idle")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .disabled(store.activePoolCount == 0)

                HStack(spacing: 6) {
                    Button {
                        Task { await store.cleanDisk() }
                    } label: {
                        Label("Prune Disk", systemImage: "trash")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .disabled(store.isJobRunning(key: "cleanup:disk"))

                    Button {
                        store.openShell()
                    } label: {
                        Label("Shell", systemImage: "apple.terminal")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                }
            }

            // Quick Distro Shells
            if !store.snapshots.isEmpty {
                Divider()
                VStack(alignment: .leading, spacing: 5) {
                    Text("Quick Distro Shells")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .textCase(.uppercase)

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 6) {
                        ForEach(store.snapshots.prefix(6)) { snap in
                            Button {
                                store.openShell(snapshot: snap.name)
                            } label: {
                                HStack(spacing: 6) {
                                    DistroBadgeIcon(snapshotName: snap.name, size: 16)
                                    Text(snap.name)
                                        .font(.caption.weight(.medium))
                                        .lineLimit(1)
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 8)
                                .padding(.vertical, 5)
                                .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 6))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }

            if !store.apps.isEmpty {
                Divider()
                VStack(alignment: .leading, spacing: 5) {
                    Text("Linux Apps")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .textCase(.uppercase)

                    ForEach(store.apps.prefix(4)) { app in
                        Button {
                            Task { await store.launchApp(app) }
                        } label: {
                            HStack(spacing: 8) {
                                AppBundleIconView(bundlePath: app.bundlePath, isGui: app.isGui, size: 18)
                                Text(app.name)
                                    .font(.callout)
                                    .lineLimit(1)
                                Spacer()
                                Text(app.snapshot)
                                    .font(.caption2)
                                    .foregroundStyle(.tertiary)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .padding(.vertical, 1)
                    }
                }
            }

            Divider()

            // Footer
            HStack(spacing: 10) {
                Button {
                    openWindow(id: "control-center")
                    NSApp.activate(ignoringOtherApps: true)
                } label: {
                    Label("Control Center", systemImage: "macwindow")
                }
                .buttonStyle(.borderless)

                Spacer()

                SettingsLink {
                    Image(systemName: "gearshape")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .help("Settings (⌘,)")

                Button {
                    store.openURL(CowshDocs.home)
                } label: {
                    Label("Docs", systemImage: "book")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)

                Button("Quit") {
                    NSApp.terminate(nil)
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
            }
            .font(.callout)
        }
        .padding(14)
        .frame(width: 340)
        .onAppear {
            Task { await store.refreshTelemetry() }
        }
    }
}

private struct MetricMiniCard: View {
    let title: String
    let value: String
    let subtitle: String
    let accent: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.caption2)
                .foregroundStyle(.secondary)
            Text(value)
                .font(.system(.callout, design: .rounded).weight(.bold))
                .foregroundStyle(accent == .secondary ? .primary : accent)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
            Text(subtitle)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))
    }
}
