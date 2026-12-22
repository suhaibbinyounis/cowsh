import AppKit
import Foundation
import SwiftUI

enum CowshDocs {
    static let home = URL(string: "https://cowsh.suhaib.in/")!
    static let linuxApps = URL(string: "https://cowsh.suhaib.in/linux-apps/")!
    static let workerPool = URL(string: "https://cowsh.suhaib.in/worker-pool/")!
    static let distros = URL(string: "https://cowsh.suhaib.in/distros-and-cowfile/")!
    static let troubleshooting = URL(string: "https://cowsh.suhaib.in/troubleshooting/")!
    static let cli = URL(string: "https://cowsh.suhaib.in/cli/")!
    static let github = URL(string: "https://github.com/suhaibbinyounis/cowsh")!
    static let releases = URL(string: "https://github.com/suhaibbinyounis/cowsh/releases")!
    static let latestRelease = URL(string: "https://github.com/suhaibbinyounis/cowsh/releases/latest")!
}

enum ByteFormat {
    static func file(_ bytes: UInt64) -> String {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        formatter.allowedUnits = [.useBytes, .useKB, .useMB, .useGB, .useTB]
        return formatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))))
    }

    static func memory(_ bytes: UInt64) -> String {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .memory
        formatter.allowedUnits = [.useKB, .useMB, .useGB]
        return formatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))))
    }

    static func compactMemory(_ bytes: UInt64) -> String {
        let mb = Double(bytes) / (1024.0 * 1024.0)
        if mb >= 1024.0 {
            return String(format: "%.1f GB", mb / 1024.0)
        } else if mb >= 10.0 {
            return String(format: "%.0f MB", mb)
        } else if mb >= 0.5 {
            return String(format: "%.1f MB", mb)
        } else {
            return "0 MB"
        }
    }
}

enum SidebarTab: String, CaseIterable, Identifiable, Sendable {
    case overview = "Overview"
    case snapshots = "Snapshots"
    case apps = "Linux Apps"
    case shimsIde = "Shims & IDE"
    case powerTools = "Build & Matrix"
    case diagnostics = "Diagnostics"

    var id: String { rawValue }

    var systemImage: String {
        switch self {
        case .overview: return "gauge.with.dots.needle.33percent"
        case .snapshots: return "shippingbox.fill"
        case .apps: return "square.grid.2x2.fill"
        case .shimsIde: return "terminal.fill"
        case .powerTools: return "hammer.fill"
        case .diagnostics: return "stethoscope"
        }
    }

    var shortcutNumber: Int {
        switch self {
        case .overview: return 1
        case .snapshots: return 2
        case .apps: return 3
        case .shimsIde: return 4
        case .powerTools: return 5
        case .diagnostics: return 6
        }
    }
}

enum AppsSubTab: String, CaseIterable, Identifiable, Sendable {
    case installed = "Installed"
    case discover = "Discover & Search"

    var id: String { rawValue }
}

enum JobKind: String, Sendable, Equatable {
    case install
    case distro
    case cleanup
    case pool
    case appAction
    case update
    case repair
    case build
    case matrix
    case bench
    case other

    var systemImage: String {
        switch self {
        case .install: return "arrow.down.circle.fill"
        case .distro: return "shippingbox.fill"
        case .cleanup: return "sparkles"
        case .pool: return "bolt.fill"
        case .appAction: return "app.badge"
        case .update: return "arrow.triangle.2.circlepath.circle.fill"
        case .repair: return "wrench.and.screwdriver.fill"
        case .build: return "hammer.fill"
        case .matrix: return "square.grid.3x3.fill"
        case .bench: return "stopwatch.fill"
        case .other: return "gearshape.fill"
        }
    }
}

enum PreferredTerminal: String, CaseIterable, Identifiable, Sendable {
    case terminal = "Terminal"
    case ghostty = "Ghostty"
    case iterm2 = "iTerm"
    case warp = "Warp"
    case wezterm = "WezTerm"

    var id: String { rawValue }

    var displayName: String {
        switch self {
        case .terminal: return "Apple Terminal"
        case .ghostty: return "Ghostty"
        case .iterm2: return "iTerm2"
        case .warp: return "Warp"
        case .wezterm: return "WezTerm"
        }
    }

    var bundleIdentifiers: [String] {
        switch self {
        case .terminal: return ["com.apple.Terminal"]
        case .ghostty: return ["com.mitchellh.ghostty"]
        case .iterm2: return ["com.googlecode.iterm2"]
        case .warp: return ["dev.warp.Warp-Stable", "dev.warp.Warp"]
        case .wezterm: return ["com.github.wez.wezterm"]
        }
    }

    var isInstalled: Bool {
        if self == .terminal { return true }
        return bundleIdentifiers.contains { NSWorkspace.shared.urlForApplication(withBundleIdentifier: $0) != nil }
    }
}

enum PreferredEditor: String, CaseIterable, Identifiable, Sendable {
    case cursor = "cursor"
    case vscode = "vscode"
    case zed = "zed"

    var id: String { rawValue }

    var displayName: String {
        switch self {
        case .cursor: return "Cursor"
        case .vscode: return "VS Code"
        case .zed: return "Zed"
        }
    }
}

enum McpClientTarget: String, CaseIterable, Identifiable, Sendable {
    case claudeDesktop = "Claude Desktop"
    case cursor = "Cursor"
    case windsurf = "Windsurf"

    var id: String { rawValue }

    var configURL: URL {
        let home = FileManager.default.homeDirectoryForCurrentUser
        switch self {
        case .claudeDesktop:
            return home.appendingPathComponent("Library/Application Support/Claude/claude_desktop_config.json")
        case .cursor:
            return home.appendingPathComponent(".cursor/mcp.json")
        case .windsurf:
            return home.appendingPathComponent(".codeium/windsurf/mcp_config.json")
        }
    }

    var isConfigPresent: Bool {
        FileManager.default.fileExists(atPath: configURL.path)
    }
}

struct ShellLaunchOptions: Sendable, Equatable {
    var snapshot: String? = nil
    var hostMountPath: String = ""
    var guestMountPath: String = "/work"
    var mountReadOnly: Bool = false
    var enableNet: Bool = false
    var netAllow: String = ""
    var persist: Bool = false
    var portForwards: String = ""
    var initialCommand: String = ""
}

struct MatrixTargetResult: Identifiable, Sendable, Equatable {
    let id = UUID()
    let target: String
    let passed: Bool
    let exitCode: Int32?
    let durationMs: Double?
    let output: String
    let error: String?
}

struct KeptCloneInfo: Identifiable, Sendable, Equatable {
    var id: String { path }
    let name: String
    let path: String
    let sizeBytes: UInt64
    let modifiedAt: Date?
}

enum UpdateCheckStatus: Sendable, Equatable {
    case idle
    case checking
    case upToDate(current: String, latest: String)
    case updateAvailable(current: String, latest: String, releaseURL: URL)
    case failed(String)
}

enum SnapshotHealth: Sendable, Equatable {
    case unknown
    case checking
    case healthy
    case broken(String)

    var isBroken: Bool {
        if case .broken = self { return true }
        return false
    }

    var isHealthy: Bool {
        if case .healthy = self { return true }
        return false
    }

    var isChecking: Bool {
        if case .checking = self { return true }
        return false
    }

    var reason: String? {
        if case let .broken(msg) = self { return msg }
        return nil
    }
}

struct BackgroundJob: Identifiable, Sendable, Equatable {
    let id: UUID
    let key: String
    let title: String
    let kind: JobKind
    let startedAt: Date

    init(id: UUID = UUID(), key: String, title: String, kind: JobKind, startedAt: Date = Date()) {
        self.id = id
        self.key = key
        self.title = title
        self.kind = kind
        self.startedAt = startedAt
    }
}

enum CowshProcessRole: String, Sendable, Equatable {
    case warmPool = "Warm Pool"
    case poolWorker = "Pool Worker"
    case guiApp = "GUI App"
    case ideSession = "IDE Session"
    case shell = "VM / Shell"
    case other = "Cowsh"

    var systemImage: String {
        switch self {
        case .warmPool: return "bolt.fill"
        case .poolWorker: return "cpu"
        case .guiApp: return "macwindow"
        case .ideSession: return "chevron.left.forwardslash.chevron.right"
        case .shell: return "terminal.fill"
        case .other: return "gearshape"
        }
    }
}

struct CowshProcessInfo: Identifiable, Sendable, Equatable {
    var id: Int32 { pid }
    let pid: Int32
    let ppid: Int32
    let cpuPercent: Double
    let rssBytes: UInt64
    let elapsed: String
    let role: CowshProcessRole
    let summary: String
    let commandLine: String

    /// Equivalent number of CPU cores consumed (100% ps pcpu = 1.0 core).
    var coresUsed: Double { cpuPercent / 100.0 }

    /// Percentage of total host Mac CPU capacity (0...100%).
    func macCpuPercent(hostCores: Int) -> Double {
        let cores = max(1, hostCores)
        return min(100.0, cpuPercent / Double(cores))
    }
}

struct PerformanceSample: Identifiable, Sendable, Equatable {
    let id = UUID()
    let timestamp: Date
    let cpuPercent: Double
    let ramBytes: UInt64
}

struct HostMemoryInfo: Sendable, Equatable {
    var totalBytes: UInt64 = ProcessInfo.processInfo.physicalMemory
    var usedBytes: UInt64 = 0
}

struct PoolStatus: Sendable, Codable, Equatable {
    let running: Bool
    let snapshot: String
    let ready: Int
    let targetSize: Int
    let warming: Int
    let busy: Int
    let pid: Int?
    let hits: Int
    let coordinatorPhysBytes: UInt64
    let workersPhysBytes: UInt64
    let coordinatorRssBytes: UInt64
    let workersRssBytes: UInt64

    var totalPhysBytes: UInt64 { coordinatorPhysBytes + workersPhysBytes }
    var totalRssBytes: UInt64 { coordinatorRssBytes + workersRssBytes }

    enum CodingKeys: String, CodingKey {
        case running, snapshot, ready, warming, busy, pid, hits
        case targetSize = "target_size"
        case coordinatorPhysBytes = "coordinator_phys_bytes"
        case workersPhysBytes = "workers_phys_bytes"
        case coordinatorRssBytes = "coordinator_rss_bytes"
        case workersRssBytes = "workers_rss_bytes"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let decodedPid = try c.decodeIfPresent(Int.self, forKey: .pid)
        let decodedTarget = try c.decodeIfPresent(Int.self, forKey: .targetSize) ?? 0
        running = try c.decodeIfPresent(Bool.self, forKey: .running) ?? (decodedPid != nil && decodedTarget > 0)
        snapshot = try c.decodeIfPresent(String.self, forKey: .snapshot) ?? "default"
        ready = try c.decodeIfPresent(Int.self, forKey: .ready) ?? 0
        targetSize = decodedTarget
        warming = try c.decodeIfPresent(Int.self, forKey: .warming) ?? 0
        busy = try c.decodeIfPresent(Int.self, forKey: .busy) ?? 0
        pid = decodedPid
        hits = try c.decodeIfPresent(Int.self, forKey: .hits) ?? 0
        coordinatorPhysBytes = try c.decodeIfPresent(UInt64.self, forKey: .coordinatorPhysBytes) ?? 0
        workersPhysBytes = try c.decodeIfPresent(UInt64.self, forKey: .workersPhysBytes) ?? 0
        coordinatorRssBytes = try c.decodeIfPresent(UInt64.self, forKey: .coordinatorRssBytes) ?? 0
        workersRssBytes = try c.decodeIfPresent(UInt64.self, forKey: .workersRssBytes) ?? 0
    }
}

struct SnapshotManifestDisk: Sendable, Codable {
    let ramSize: UInt64?
    let diskSize: UInt64?
    let diskFile: String?
    let vcpuCount: Int?
    let createdAtUnix: Double?
    let vmmVersion: String?

    enum CodingKeys: String, CodingKey {
        case ramSize = "ram_size"
        case diskSize = "disk_size"
        case diskFile = "disk_file"
        case vcpuCount = "vcpu_count"
        case createdAtUnix = "created_at_unix"
        case vmmVersion = "vmm_version"
    }
}

struct SnapshotInfo: Identifiable, Sendable, Equatable {
    var id: String { name }
    let name: String
    let ramBytes: UInt64
    let diskLogicalBytes: UInt64
    let allocatedBytes: UInt64
    let vcpuCount: Int
    let createdAt: Date?
    let isDefault: Bool
    let poolStatus: PoolStatus?
    let structuralIssue: String?

    /// Exact preset match used for destructive repair/rebuild decisions.
    var detectedPreset: DistroPreset? {
        DistroPreset(rawValue: name.lowercased())
    }

    /// Token-bounded preset match for display icons only (never matches substrings like "avoid-ci").
    var badgePreset: DistroPreset? {
        DistroPreset.badgePreset(for: name)
    }

    var canAutoRebuild: Bool {
        name == "default" || detectedPreset != nil
    }

    var repairActionLabel: String {
        if name == "default" { return "Rebuild Default" }
        if let preset = detectedPreset { return "Rebuild \(preset.displayName)" }
        return "Remove Broken"
    }
}

struct LinuxAppSpecDisk: Sendable, Codable {
    let slug: String
    let name: String
    let comment: String?
    let snapshot: String?
    let exec: String
    let terminal: Bool?
    let gui: Bool?
    let net: Bool?
    let mountHome: Bool?
    let persist: Bool?
    let bundlePath: String?
    let categories: [String]?

    enum CodingKeys: String, CodingKey {
        case slug, name, comment, snapshot, exec, terminal, gui, net, persist, categories
        case mountHome = "mount_home"
        case bundlePath = "bundle_path"
    }
}

struct LinuxAppInfo: Identifiable, Sendable, Equatable {
    var id: String { slug }
    let slug: String
    let name: String
    let comment: String
    let snapshot: String
    let exec: String
    let isGui: Bool
    let isTerminal: Bool
    let bundlePath: String?
    let categories: [String]
}

struct ShimInfo: Identifiable, Sendable, Equatable {
    var id: String { alias }
    let alias: String
    let detail: String
}

struct IdeSessionInfo: Identifiable, Sendable, Equatable {
    var id: String { name }
    let name: String
    let detail: String
}

struct StorageSummary: Sendable, Equatable {
    var snapshotsAllocatedBytes: UInt64 = 0
    var snapshotsLogicalBytes: UInt64 = 0
    var cacheBytes: UInt64 = 0
    var tmpBytes: UInt64 = 0

    var totalAllocatedBytes: UInt64 { snapshotsAllocatedBytes + cacheBytes + tmpBytes }
    var reclaimableBytes: UInt64 { cacheBytes + tmpBytes }
}

struct CommandLogEntry: Identifiable, Sendable, Equatable {
    let id: UUID
    let timestamp: Date
    let command: String
    var output: String
    var exitCode: Int32?
    var isRunning: Bool

    init(
        id: UUID = UUID(),
        timestamp: Date = Date(),
        command: String,
        output: String = "",
        exitCode: Int32? = nil,
        isRunning: Bool = true
    ) {
        self.id = id
        self.timestamp = timestamp
        self.command = command
        self.output = output
        self.exitCode = exitCode
        self.isRunning = isRunning
    }
}

enum DistroPreset: String, CaseIterable, Identifiable, Sendable {
    case ubuntu
    case alpine
    case debian
    case fedora
    case kali
    case void
    case rocky
    case alma
    case opensuse
    case centos
    case amazon
    case oracle

    var id: String { rawValue }

    /// Exact match or token-bounded match for badge display (e.g. "alpine-2" -> .alpine, "avoid-ci" -> nil).
    static func badgePreset(for snapshotName: String) -> DistroPreset? {
        let lower = snapshotName.lowercased()
        if let exact = DistroPreset(rawValue: lower) {
            return exact
        }
        let tokens = lower.split(whereSeparator: { !$0.isLetter && !$0.isNumber }).map(String.init)
        if let first = tokens.first, let match = DistroPreset(rawValue: first) {
            return match
        }
        return tokens.compactMap { DistroPreset(rawValue: $0) }.first
    }

    /// Sanitizes a folder/display name into a valid cowsh snapshot, session, or tag slug.
    static func sanitizeSlug(_ raw: String, fallback: String = "custom") -> String {
        let lower = raw.lowercased()
        var out = ""
        var prevDash = false
        for ch in lower {
            if (ch.isASCII && (ch.isLetter || ch.isNumber)) || ch == "_" || ch == "." {
                out.append(ch)
                prevDash = false
            } else if !prevDash && !out.isEmpty {
                out.append("-")
                prevDash = true
            }
        }
        let trimmed = out.trimmingCharacters(in: CharacterSet(charactersIn: "-._"))
        let capped = String(trimmed.prefix(64)).trimmingCharacters(in: CharacterSet(charactersIn: "-._"))
        return capped.isEmpty ? fallback : capped
    }

    var displayName: String {
        switch self {
        case .ubuntu: return "Ubuntu"
        case .alpine: return "Alpine Linux"
        case .debian: return "Debian"
        case .fedora: return "Fedora"
        case .kali: return "Kali Linux"
        case .void: return "Void Linux"
        case .rocky: return "Rocky Linux"
        case .alma: return "AlmaLinux"
        case .opensuse: return "openSUSE"
        case .centos: return "CentOS Stream"
        case .amazon: return "Amazon Linux"
        case .oracle: return "Oracle Linux"
        }
    }

    var packageManagerLabel: String {
        switch self {
        case .ubuntu, .debian, .kali: return "apt"
        case .alpine: return "apk"
        case .fedora, .rocky, .alma, .centos, .amazon, .oracle: return "dnf"
        case .opensuse: return "zypper"
        case .void: return "xbps"
        }
    }

    var tagline: String {
        switch self {
        case .ubuntu: return "Best all-round GUI & dev ecosystem"
        case .alpine: return "Ultra-lightweight musl base, fastest boot"
        case .debian: return "Rock-solid upstream Linux foundation"
        case .fedora: return "Cutting-edge packages & Wayland stack"
        case .kali: return "Rolling security, auditing & pentesting"
        case .void: return "Minimal rolling release with fast xbps"
        case .rocky: return "Enterprise RHEL-compatible workstation"
        case .alma: return "Community RHEL-compatible enterprise OS"
        case .opensuse: return "Rolling Tumbleweed & zypper tooling"
        case .centos: return "Upstream RHEL rolling development stream"
        case .amazon: return "AWS cloud-native 2023 runtime"
        case .oracle: return "Enterprise Linux 9 with dnf toolchain"
        }
    }

    var badgeSymbol: String {
        switch self {
        case .ubuntu: return "circle.hexagongrid.fill"
        case .alpine: return "mountain.2.fill"
        case .debian: return "hurricane"
        case .fedora: return "f.cursive.circle.fill"
        case .kali: return "bolt.shield.fill"
        case .void: return "circle.circle.fill"
        case .rocky: return "shield.lefthalf.filled"
        case .alma: return "seal.fill"
        case .opensuse: return "leaf.fill"
        case .centos: return "square.grid.3x3.fill"
        case .amazon: return "cloud.fill"
        case .oracle: return "cylinder.split.1x2.fill"
        }
    }

    var ociImage: String {
        switch self {
        case .ubuntu: return "ubuntu:24.04"
        case .alpine: return "alpine:3.21"
        case .debian: return "debian:12-slim"
        case .fedora: return "fedora:41"
        case .kali: return "kalilinux/kali-rolling:latest"
        case .void: return "ghcr.io/void-linux/void-glibc:latest"
        case .rocky: return "rockylinux:9"
        case .alma: return "almalinux:9"
        case .opensuse: return "opensuse/tumbleweed:latest"
        case .centos: return "quay.io/centos/centos:stream9"
        case .amazon: return "amazonlinux:2023"
        case .oracle: return "oraclelinux:9"
        }
    }

    var defaultRamMb: Int {
        self == .alpine ? 256 : 512
    }

    var defaultDiskMb: Int {
        self == .alpine ? 1024 : 4096
    }

    var brandColors: (Color, Color) {
        switch self {
        case .ubuntu: return (Color(red: 0.91, green: 0.33, blue: 0.13), Color(red: 0.78, green: 0.20, blue: 0.08))
        case .alpine: return (Color(red: 0.05, green: 0.42, blue: 0.65), Color(red: 0.09, green: 0.28, blue: 0.48))
        case .debian: return (Color(red: 0.84, green: 0.05, blue: 0.32), Color(red: 0.58, green: 0.02, blue: 0.22))
        case .fedora: return (Color(red: 0.24, green: 0.43, blue: 0.78), Color(red: 0.15, green: 0.26, blue: 0.52))
        case .kali: return (Color(red: 0.14, green: 0.46, blue: 0.92), Color(red: 0.07, green: 0.20, blue: 0.48))
        case .void: return (Color(red: 0.28, green: 0.50, blue: 0.38), Color(red: 0.14, green: 0.30, blue: 0.22))
        case .rocky: return (Color(red: 0.07, green: 0.72, blue: 0.48), Color(red: 0.03, green: 0.48, blue: 0.34))
        case .alma: return (Color(red: 0.04, green: 0.58, blue: 0.82), Color(red: 0.05, green: 0.35, blue: 0.60))
        case .opensuse: return (Color(red: 0.45, green: 0.73, blue: 0.15), Color(red: 0.26, green: 0.54, blue: 0.08))
        case .centos: return (Color(red: 0.58, green: 0.24, blue: 0.68), Color(red: 0.36, green: 0.14, blue: 0.48))
        case .amazon: return (Color(red: 0.96, green: 0.56, blue: 0.11), Color(red: 0.76, green: 0.36, blue: 0.05))
        case .oracle: return (Color(red: 0.78, green: 0.16, blue: 0.16), Color(red: 0.54, green: 0.09, blue: 0.09))
        }
    }
}

enum PackageManagerChoice: String, CaseIterable, Identifiable, Sendable {
    case apt
    case apk
    case dnf
    case flatpak

    var id: String { rawValue }
    var displayName: String { rawValue }

    var defaultDistro: String {
        switch self {
        case .apt, .flatpak: return "debian"
        case .apk: return "alpine"
        case .dnf: return "fedora"
        }
    }
}

struct PackageSearchResult: Identifiable, Sendable, Equatable {
    var id: String { "\(manager.rawValue):\(name)" }
    let name: String
    let summary: String
    let manager: PackageManagerChoice
    let isInstalled: Bool
}

enum PackagePreflightStatus: Sendable, Equatable {
    case compatible(
        packageName: String,
        manager: PackageManagerChoice,
        arch: String,
        version: String,
        downloadSize: String?,
        installedSize: String?,
        summary: String,
        alreadyInstalled: Bool
    )
    case incompatible(
        packageName: String,
        reason: String,
        suggestion: String?
    )
    case notFound(
        packageName: String,
        reason: String
    )
}

struct CuratedAppItem: Identifiable, Sendable, Equatable {
    var id: String { packageName }
    let name: String
    let packageName: String
    let manager: PackageManagerChoice
    let category: String
    let summary: String
    let icon: String
    let tint: Color
}

enum AppCatalog {
    static let categories: [String] = ["All", "Graphics", "DevTools", "Office", "Media", "Games"]

    static let featured: [CuratedAppItem] = [
        CuratedAppItem(name: "GIMP", packageName: "gimp", manager: .apt, category: "Graphics", summary: "Image editor & retouching", icon: "paintbrush.pointed.fill", tint: .orange),
        CuratedAppItem(name: "Inkscape", packageName: "inkscape", manager: .apt, category: "Graphics", summary: "Vector illustration studio", icon: "beziercurve", tint: .purple),
        CuratedAppItem(name: "Blender", packageName: "blender", manager: .apt, category: "Graphics", summary: "3D modeling & animation", icon: "cube.transparent.fill", tint: .orange),
        CuratedAppItem(name: "LibreOffice", packageName: "libreoffice", manager: .apt, category: "Office", summary: "Docs, sheets & slides", icon: "doc.richtext.fill", tint: .blue),
        CuratedAppItem(name: "MPV Player", packageName: "mpv", manager: .apt, category: "Media", summary: "Fast lightweight media player", icon: "play.tv.fill", tint: .indigo),
        CuratedAppItem(name: "Audacity", packageName: "audacity", manager: .apt, category: "Media", summary: "Multi-track audio editor", icon: "waveform", tint: .cyan),
        CuratedAppItem(name: "Kdenlive", packageName: "kdenlive", manager: .apt, category: "Media", summary: "Non-linear video editor", icon: "film.fill", tint: .pink),
        CuratedAppItem(name: "Wireshark", packageName: "wireshark", manager: .apt, category: "DevTools", summary: "Network packet analyzer", icon: "network", tint: .teal),
        CuratedAppItem(name: "Meld", packageName: "meld", manager: .apt, category: "DevTools", summary: "Visual diff & merge tool", icon: "arrow.left.arrow.right.square.fill", tint: .mint),
        CuratedAppItem(name: "SuperTuxKart", packageName: "supertuxkart", manager: .apt, category: "Games", summary: "3D arcade kart racer", icon: "gamecontroller.fill", tint: .green),
        CuratedAppItem(name: "Xonotic", packageName: "xonotic", manager: .apt, category: "Games", summary: "Fast-paced arena FPS", icon: "scope", tint: .red),
        CuratedAppItem(name: "0 A.D.", packageName: "0ad", manager: .apt, category: "Games", summary: "Historical 3D RTS game", icon: "shield.lefthalf.filled", tint: .brown),
    ]

    static let knownIncompatible: [String: (reason: String, suggestion: String?)] = [
        "steam": ("Steam for Linux is x86/x86_64 only and has no native ARM64 build.", "Try ARM64-native Linux games like supertuxkart, xonotic, or 0ad."),
        "steam-installer": ("Steam for Linux is x86/x86_64 only and has no native ARM64 build.", "Try ARM64-native Linux games like supertuxkart, xonotic, or 0ad."),
        "discord": ("Discord only ships official Linux builds for x86_64.", "Use Discord's native macOS app or open it in Firefox/Chromium."),
        "spotify": ("Spotify's Linux client is x86_64 only.", "Use Spotify's native macOS app or web player."),
        "spotify-client": ("Spotify's Linux client is x86_64 only.", "Use Spotify's native macOS app or web player."),
        "google-chrome": ("Google Chrome for Linux is x86_64 only (no ARM64 .deb).", "Try chromium or firefox instead."),
        "google-chrome-stable": ("Google Chrome for Linux is x86_64 only (no ARM64 .deb).", "Try chromium or firefox instead."),
        "slack": ("Slack for Linux only ships x86_64 packages.", "Use Slack's native macOS app."),
        "slack-desktop": ("Slack for Linux only ships x86_64 packages.", "Use Slack's native macOS app."),
        "zoom": ("Zoom's Linux package is x86_64 only.", "Use Zoom's native macOS app."),
        "snapd": ("Snap requires systemd and AppArmor, which cowsh microVMs omit for sub-15ms boot.", "Install the native apt, apk, dnf, or flatpak package instead."),
        "wine": ("Windows x86 translation via Wine requires x86 emulation not built into ARM64 microVMs.", nil),
    ]
}
