import AppKit
import Foundation
import SwiftUI

extension CowshStore {
    // MARK: - Native macOS File/Folder Pickers

    func pickFolder(title: String = "Choose Folder", prompt: String = "Select") -> String? {
        let panel = NSOpenPanel()
        panel.title = title
        panel.prompt = prompt
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        return panel.runModal() == .OK ? panel.url?.path : nil
    }

    func pickFile(title: String = "Choose File", prompt: String = "Select") -> String? {
        let panel = NSOpenPanel()
        panel.title = title
        panel.prompt = prompt
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        return panel.runModal() == .OK ? panel.url?.path : nil
    }

    func copyToClipboard(_ text: String, toast: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        showToast(toast)
    }

    // MARK: - Interactive Shims & IDE

    func addShim(
        command: String,
        alias: String = "",
        snapshot: String? = nil,
        guestDir: String = "",
        enableNet: Bool = false,
        readOnly: Bool = false
    ) async -> Bool {
        let cleanCmd = command.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanCmd.isEmpty else {
            showToast("Command name is required", isError: true)
            return false
        }
        guard !cleanCmd.hasPrefix("-") else {
            showToast("Command name cannot start with '-'", isError: true)
            return false
        }
        var args = ["shim", "add", cleanCmd]
        let cleanAlias = alias.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanAlias.isEmpty {
            guard !cleanAlias.hasPrefix("-") else {
                showToast("Alias cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--as", cleanAlias])
        }
        if let snapshot, !snapshot.isEmpty {
            guard !snapshot.hasPrefix("-") else {
                showToast("Snapshot name cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["-d", snapshot])
        }
        let cleanGuestDir = guestDir.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanGuestDir.isEmpty {
            guard !cleanGuestDir.hasPrefix("-") else {
                showToast("Guest dir cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--guest-dir", cleanGuestDir])
        }
        if enableNet {
            args.append("--net")
        }
        if readOnly {
            args.append("--ro")
        }

        let label = cleanAlias.isEmpty ? cleanCmd : cleanAlias
        let res = await runCowsh(
            key: "shim:add:\(label)",
            title: "Adding shim \(label)",
            kind: .other,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Created shim '\(label)'")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Failed to add shim")
            showToast("Failed to add shim: \(reason)", isError: true)
            return false
        }
    }

    func copyShimPathSnippet() {
        copyToClipboard("eval \"$(cowsh shim path)\"", toast: "Copied shell PATH snippet to clipboard")
    }

    func startIdeSession(
        projectPath: String,
        name: String = "",
        snapshot: String? = nil,
        port: String = "",
        guestDir: String = "",
        readOnly: Bool = false,
        openEditor: PreferredEditor? = nil
    ) async -> Bool {
        let cleanPath = projectPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanPath.isEmpty else {
            showToast("Project folder is required", isError: true)
            return false
        }
        guard !cleanPath.hasPrefix("-") else {
            showToast("Project folder path cannot start with '-'", isError: true)
            return false
        }
        var args = ["ide", "up", cleanPath]
        let cleanName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanName.isEmpty {
            guard !cleanName.hasPrefix("-") else {
                showToast("Session name cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--name", cleanName])
        }
        if let snapshot, !snapshot.isEmpty {
            guard !snapshot.hasPrefix("-") else {
                showToast("Snapshot name cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["-d", snapshot])
        }
        let cleanPort = port.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanPort.isEmpty {
            guard let parsedPort = Int(cleanPort), (1...65535).contains(parsedPort) else {
                showToast("SSH port must be between 1 and 65535", isError: true)
                return false
            }
            args.append(contentsOf: ["--port", "\(parsedPort)"])
        }
        let cleanGuest = guestDir.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanGuest.isEmpty {
            guard !cleanGuest.hasPrefix("-") else {
                showToast("Guest dir cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--guest-dir", cleanGuest])
        }
        if readOnly {
            args.append("--ro")
        }
        if let editor = openEditor {
            args.append(contentsOf: ["--open", editor.rawValue])
        }

        let label = cleanName.isEmpty ? URL(fileURLWithPath: cleanPath).lastPathComponent : cleanName
        let res = await runCowsh(
            key: "ide:up:\(label)",
            title: "Starting IDE session (\(label))...",
            kind: .other,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Started IDE session '\(label)'")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Failed to start IDE session")
            showToast("IDE session failed: \(reason)", isError: true)
            return false
        }
    }

    func installIdeSshConfig() async {
        let res = await runCowsh(
            key: "ide:ssh-config",
            title: "Installing ~/.ssh/config entry",
            kind: .other,
            arguments: ["ide", "ssh-config", "--install"],
            autoRefresh: false
        )
        if res?.exitCode == 0 {
            showToast("Installed cowsh SSH config in ~/.ssh/config")
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "SSH config install failed")
            showToast(reason, isError: true)
        }
    }

    // MARK: - Custom Linux App

    func addCustomApp(
        command: String,
        name: String = "",
        slug: String = "",
        snapshot: String? = nil,
        ephemeral: Bool = false,
        terminal: Bool = false,
        noGui: Bool = false,
        noNet: Bool = false,
        noHome: Bool = false
    ) async -> Bool {
        let cleanCmd = command.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanCmd.isEmpty else {
            showToast("Guest command is required", isError: true)
            return false
        }
        guard !cleanCmd.hasPrefix("-") else {
            showToast("Guest command cannot start with '-'", isError: true)
            return false
        }
        var args = ["app", "add", cleanCmd]
        let cleanName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanName.isEmpty {
            guard !cleanName.hasPrefix("-") else {
                showToast("Display name cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--name", cleanName])
        }
        let cleanSlug = slug.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanSlug.isEmpty {
            guard !cleanSlug.hasPrefix("-") else {
                showToast("Slug cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["--as", cleanSlug])
        }
        if let snapshot, !snapshot.isEmpty {
            guard !snapshot.hasPrefix("-") else {
                showToast("Snapshot name cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["-d", snapshot])
        }
        if ephemeral { args.append("--ephemeral") }
        if terminal { args.append("--terminal") }
        if noGui { args.append("--no-gui") }
        if noNet { args.append("--no-net") }
        if noHome { args.append("--no-home") }

        let label = cleanName.isEmpty ? cleanCmd : cleanName
        let res = await runCowsh(
            key: "app:add:\(label)",
            title: "Creating macOS launcher for \(label)",
            kind: .appAction,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Added '\(label)' to Applications")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Failed to add app")
            showToast("Failed to add app: \(reason)", isError: true)
            return false
        }
    }

    // MARK: - Advanced Snapshot Operations

    func inspectSnapshot(_ name: String) async -> String {
        let res = await runCowsh(
            key: "snap:inspect:\(name)",
            title: "Inspecting \(name)",
            kind: .other,
            arguments: ["snapshot", "inspect", name],
            autoRefresh: false
        )
        return res?.combinedOutput ?? "Unable to inspect snapshot."
    }

    func branchSnapshot(
        from baseName: String,
        newName: String,
        setupCommand: String = "",
        enableNet: Bool = true,
        memoryMb: Int? = nil
    ) async -> Bool {
        let cleanNew = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanNew.isEmpty else {
            showToast("New snapshot name is required", isError: true)
            return false
        }
        guard !cleanNew.hasPrefix("-"), !baseName.hasPrefix("-") else {
            showToast("Snapshot name cannot start with '-'", isError: true)
            return false
        }
        // `--from-snapshot` cannot be combined with `--cpus` or `--disk-size`.
        var args = ["freeze", cleanNew, "--from-snapshot", baseName]
        let cleanCmd = setupCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanCmd.isEmpty {
            args.append(contentsOf: ["-c", cleanCmd])
        }
        if enableNet {
            args.append("--net")
        }
        if let memoryMb {
            args.append(contentsOf: ["-m", "\(memoryMb)"])
        }
        let res = await runCowsh(
            key: "snap:branch:\(cleanNew)",
            title: "Branching \(baseName) -> \(cleanNew)...",
            kind: .distro,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Created snapshot '\(cleanNew)' from '\(baseName)'")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Branch failed")
            showToast("Branch failed: \(reason)", isError: true)
            return false
        }
    }

    func resizeSnapshotDisk(snapshotName: String, newSizeMb: Int) async -> Bool {
        guard !snapshotName.hasPrefix("-") else {
            showToast("Invalid snapshot name", isError: true)
            return false
        }
        let snapDir = cowshHome
            .appendingPathComponent("snapshots", isDirectory: true)
            .appendingPathComponent(snapshotName, isDirectory: true)
        let manifestURL = snapDir.appendingPathComponent("manifest.json")
        guard let manifestData = try? Data(contentsOf: manifestURL),
              let manifest = try? JSONDecoder().decode(SnapshotManifestDisk.self, from: manifestData),
              let diskFile = manifest.diskFile,
              !diskFile.isEmpty,
              !diskFile.contains("/"),
              !diskFile.contains(".."),
              !diskFile.hasPrefix("-") else {
            showToast("Snapshot '\(snapshotName)' has no resizable disk image in manifest.json", isError: true)
            return false
        }
        let diskPath = snapDir.appendingPathComponent(diskFile).path
        guard !diskPath.hasPrefix("-") else {
            showToast("Invalid disk image path", isError: true)
            return false
        }
        let res = await runCowsh(
            key: "snap:resize:\(snapshotName)",
            title: "Resizing \(snapshotName) disk to \(newSizeMb) MB...",
            kind: .distro,
            arguments: ["disk", "resize", diskPath, "--size", "\(newSizeMb)"]
        )
        if res?.exitCode == 0 {
            showToast("Resized \(snapshotName) disk to \(newSizeMb) MB")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Resize failed")
            showToast("Disk resize failed: \(reason)", isError: true)
            return false
        }
    }

    func diffClone(baseSnapshot: String, clonePath: String, statOnly: Bool = true) async -> String {
        guard !baseSnapshot.hasPrefix("-"), !clonePath.hasPrefix("-") else {
            return "Invalid snapshot or clone path."
        }
        var args = ["diff", baseSnapshot, clonePath]
        if statOnly {
            args.append("--stat")
        }
        let res = await runCowsh(
            key: "clone:diff:\(URL(fileURLWithPath: clonePath).lastPathComponent)",
            title: "Diffing clone against \(baseSnapshot)",
            kind: .other,
            arguments: args,
            autoRefresh: false
        )
        return res?.combinedOutput ?? "No diff output."
    }

    func commitClone(snapshotName: String, clonePath: String, keepClone: Bool = false) async -> Bool {
        guard !snapshotName.hasPrefix("-"), !clonePath.hasPrefix("-") else {
            showToast("Invalid snapshot or clone path", isError: true)
            return false
        }
        var args = ["snapshot", "commit", snapshotName, clonePath]
        if keepClone {
            args.append("--keep-clone")
        }
        let res = await runCowsh(
            key: "clone:commit:\(snapshotName)",
            title: "Committing clone into \(snapshotName)",
            kind: .distro,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Committed changes into \(snapshotName)")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Commit failed")
            showToast("Commit failed: \(reason)", isError: true)
            return false
        }
    }

    func discardClone(clonePath: String) async -> Bool {
        guard !clonePath.hasPrefix("-") else {
            showToast("Invalid clone path", isError: true)
            return false
        }
        let name = URL(fileURLWithPath: clonePath).lastPathComponent
        let res = await runCowsh(
            key: "clone:discard:\(name)",
            title: "Discarding clone \(name)",
            kind: .cleanup,
            arguments: ["disk", "discard", clonePath]
        )
        if res?.exitCode == 0 {
            showToast("Discarded clone \(name)")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Discard failed")
            showToast("Discard failed: \(reason)", isError: true)
            return false
        }
    }

    // MARK: - Visual Matrix Runner

    func runMatrix(
        targets: [String],
        command: String,
        copyHostPath: String = "",
        enableNet: Bool = false,
        autoCreate: Bool = false,
        failFast: Bool = false
    ) async {
        let cleanTargets = targets.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        let cleanCmd = command.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanTargets.isEmpty, !cleanCmd.isEmpty else {
            showToast("Select at least one distro and enter a command", isError: true)
            return
        }

        matrixResults = []
        matrixRawOutput = ""

        var args = ["matrix", "-d", cleanTargets.joined(separator: ",")]
        let cleanCopy = copyHostPath.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanCopy.isEmpty {
            args.append(contentsOf: ["--copy", "\(cleanCopy):/work", "-w", "/work"])
        }
        if enableNet { args.append("--net") }
        if autoCreate { args.append("--auto-create") }
        if failFast { args.append("--fail-fast") }
        args.append("--json")
        args.append(contentsOf: ["-c", cleanCmd])

        let res = await runCowsh(
            key: "matrix:run",
            title: "Running matrix across \(cleanTargets.count) distro(s)...",
            kind: .matrix,
            arguments: args,
            autoRefresh: false
        )

        guard let res else { return }
        matrixRawOutput = res.combinedOutput
        let parsed = Self.parseMatrixJSON(res.stdout, fallbackTargets: cleanTargets, fallbackOutput: res.combinedOutput, exitCode: res.exitCode)
        matrixResults = parsed

        let passedCount = parsed.filter(\.passed).count
        showToast(
            "Matrix finished: \(passedCount)/\(parsed.count) passed",
            isError: passedCount < parsed.count
        )
    }

    private static func parseMatrixJSON(
        _ stdout: String,
        fallbackTargets: [String],
        fallbackOutput: String,
        exitCode: Int32
    ) -> [MatrixTargetResult] {
        // Locate JSON payload (array or object with results)
        let trimmed = stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        if let data = trimmed.data(using: .utf8),
           let json = try? JSONSerialization.jsonObject(with: data) {
            let items: [[String: Any]]
            if let arr = json as? [[String: Any]] {
                items = arr
            } else if let dict = json as? [String: Any],
                      let arr = (dict["results"] ?? dict["targets"] ?? dict["runs"]) as? [[String: Any]] {
                items = arr
            } else {
                items = []
            }

            if !items.isEmpty {
                return items.compactMap { item in
                    let target = (item["distro"] ?? item["target"] ?? item["snapshot"] ?? item["name"]) as? String ?? "unknown"
                    let code: Int32? = {
                        if let raw = item["exit_code"] ?? item["exitCode"] ?? item["code"], !(raw is NSNull) {
                            if let n = raw as? Int { return Int32(clamping: n) }
                            if let n = raw as? Int32 { return n }
                        }
                        return nil
                    }()
                    let passed: Bool = {
                        if let status = item["status"] as? String {
                            return status.lowercased() == "passed"
                        }
                        if let explicit = (item["passed"] ?? item["ok"] ?? item["success"]) as? Bool {
                            return explicit
                        }
                        return code == 0
                    }()
                    let durMs: Double? = {
                        if let ms = (item["duration_ms"] ?? item["durationMs"] ?? item["elapsed_ms"]) as? Double { return ms }
                        if let msInt = (item["duration_ms"] ?? item["durationMs"] ?? item["elapsed_ms"]) as? Int { return Double(msInt) }
                        if let sec = (item["duration_secs"] ?? item["duration"]) as? Double { return sec * 1000.0 }
                        return nil
                    }()
                    let errorMsg = (item["error"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
                    let nonEmptyError = (errorMsg?.isEmpty == false) ? errorMsg : nil
                    let out = (item["stdout"] as? String ?? "")
                    let err = (item["stderr"] as? String ?? "")
                    var parts: [String] = []
                    if let direct = item["output"] as? String, !direct.isEmpty {
                        parts.append(direct)
                    } else {
                        if !out.isEmpty { parts.append(out) }
                        if !err.isEmpty { parts.append(err) }
                    }
                    if let nonEmptyError {
                        parts.append("error: \(nonEmptyError)")
                    }
                    let combined = parts.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
                    return MatrixTargetResult(
                        target: target,
                        passed: passed,
                        exitCode: code,
                        durationMs: durMs,
                        output: combined,
                        error: nonEmptyError
                    )
                }
            }
        }

        // Fallback if CLI printed plain text instead of JSON
        return fallbackTargets.map { target in
            MatrixTargetResult(
                target: target,
                passed: exitCode == 0,
                exitCode: exitCode,
                durationMs: nil,
                output: fallbackOutput,
                error: exitCode == 0 ? nil : "Matrix command exited with code \(exitCode)"
            )
        }
    }

    // MARK: - Cowfile / Dockerfile Builder

    func runCowfileBuild(
        contextPath: String,
        cowfilePath: String = "",
        tag: String,
        memoryMb: Int = 512,
        diskSizeMb: Int = 4096,
        cpus: Int = 2,
        enableNet: Bool = true,
        noCache: Bool = false,
        force: Bool = true
    ) async -> Bool {
        let cleanContext = contextPath.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanTag = tag.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanContext.isEmpty, !cleanTag.isEmpty else {
            showToast("Build folder and snapshot tag are required", isError: true)
            return false
        }
        guard !cleanContext.hasPrefix("-"), !cleanTag.hasPrefix("-") else {
            showToast("Build folder and tag cannot start with '-'", isError: true)
            return false
        }

        buildOutput = ""
        var args = ["build", "-t", cleanTag, "-m", "\(memoryMb)", "--disk-size", "\(diskSizeMb)", "--cpus", "\(cpus)"]
        let cleanFile = cowfilePath.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanFile.isEmpty {
            guard !cleanFile.hasPrefix("-") else {
                showToast("Cowfile path cannot start with '-'", isError: true)
                return false
            }
            args.append(contentsOf: ["-f", cleanFile])
        }
        if enableNet {
            args.append("--net")
        } else {
            args.append("--no-net")
        }
        if noCache { args.append("--no-cache") }
        if force { args.append("--force") }
        args.append(cleanContext)

        let res = await runCowsh(
            key: "build:\(cleanTag)",
            title: "Building snapshot '\(cleanTag)'...",
            kind: .build,
            arguments: args,
            autoRefresh: true,
            onOutputChunk: { [weak self] chunk in
                self?.buildOutput.append(chunk)
            }
        )
        if res?.exitCode == 0 {
            showToast("Built snapshot '\(cleanTag)'")
            return true
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Build failed")
            showToast("Build failed: \(reason)", isError: true)
            return false
        }
    }

    // MARK: - One-Click MCP Setup

    var mcpConfigJSON: String {
        let bin = cowshPath ?? "/opt/homebrew/bin/cowsh"
        let payload: [String: Any] = [
            "mcpServers": [
                "cowsh": [
                    "command": bin,
                    "args": ["mcp"],
                ]
            ]
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: payload, options: [.prettyPrinted, .sortedKeys]),
              let json = String(data: data, encoding: .utf8) else {
            return "{}"
        }
        return json
    }

    func copyMcpConfig() {
        copyToClipboard(mcpConfigJSON, toast: "Copied cowsh MCP config JSON")
    }

    func installMcpConfig(for client: McpClientTarget) {
        let url = client.configURL
        let fm = FileManager.default
        let bin = cowshPath ?? "/opt/homebrew/bin/cowsh"

        do {
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            var root: [String: Any] = [:]
            do {
                let existingData = try Data(contentsOf: url)
                if !existingData.isEmpty {
                    let parsed = try JSONSerialization.jsonObject(with: existingData)
                    guard let existingObj = parsed as? [String: Any] else {
                        showToast("Aborted: \(client.rawValue) config root is not a JSON object", isError: true)
                        return
                    }
                    root = existingObj
                }
            } catch let err as NSError where err.domain == NSCocoaErrorDomain && err.code == NSFileReadNoSuchFileError {
                // File does not exist yet; create a new config object.
            } catch let err as NSError where err.domain == NSPOSIXErrorDomain && err.code == Int(ENOENT) {
                // File does not exist yet; create a new config object.
            } catch {
                showToast("Aborted: could not parse existing \(client.rawValue) config (it may contain comments or invalid JSON)", isError: true)
                return
            }

            if let existingServers = root["mcpServers"], !(existingServers is [String: Any]) {
                showToast("Aborted: \(client.rawValue) mcpServers field is not a JSON object", isError: true)
                return
            }
            var servers = (root["mcpServers"] as? [String: Any]) ?? [:]
            servers["cowsh"] = [
                "command": bin,
                "args": ["mcp"],
            ]
            root["mcpServers"] = servers

            let outData = try JSONSerialization.data(withJSONObject: root, options: [.prettyPrinted, .sortedKeys])
            try outData.write(to: url, options: .atomic)
            showToast("Installed cowsh MCP server into \(client.rawValue)")
        } catch {
            showToast("Failed to update \(client.rawValue) config: \(error.localizedDescription)", isError: true)
        }
    }

    // MARK: - Diagnostics Extras & App Bundle Update

    func runBenchmark(iterations: Int = 20, usePool: Bool = false) async {
        benchmarkOutput = ""
        var args = ["bench", "-n", "\(max(1, iterations))"]
        if usePool {
            args.append("--pool")
        }
        let res = await runCowsh(
            key: "bench:run",
            title: "Running cowsh benchmark (\(iterations) runs)...",
            kind: .bench,
            arguments: args,
            autoRefresh: false,
            onOutputChunk: { [weak self] chunk in
                self?.benchmarkOutput.append(chunk)
            }
        )
        if let res {
            if benchmarkOutput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                benchmarkOutput = res.combinedOutput
            }
            showToast(res.exitCode == 0 ? "Benchmark complete" : "Benchmark failed", isError: res.exitCode != 0)
        }
    }

    func factoryResetData() async {
        await killAllCowshProcesses()
        let res = await runCowsh(
            key: "factory-reset",
            title: "Resetting ~/.cowsh data...",
            kind: .cleanup,
            arguments: ["uninstall", "--yes", "--data-only"]
        )
        if res?.exitCode == 0 {
            snapshots = []
            apps = []
            shims = []
            ideSessions = []
            keptClones = []
            storage = StorageSummary()
            snapshotHealth = [:]
            matrixResults = []
            matrixRawOutput = ""
            buildOutput = ""
            benchmarkOutput = ""
            doctorOutput = ""
            searchResults = []
            lastSearchQuery = ""
            searchError = nil
            preflightStatus = nil
            defaultSnapshot = "default"
            showToast("Factory reset complete (kept cowsh binary)")
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Factory reset failed")
            showToast(reason, isError: true)
        }
    }

    func runQuickCommand(_ command: String, snapshot: String? = nil) async {
        let trimmed = command.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        var args: [String] = []
        if let snapshot, !snapshot.isEmpty {
            args.append(contentsOf: ["-d", snapshot])
        }
        args.append(contentsOf: ["-c", trimmed])
        let res = await runCowsh(
            key: "quick:\(UUID().uuidString.prefix(6))",
            title: "Running: \(trimmed)",
            kind: .other,
            arguments: args,
            autoRefresh: false
        )
        if let res {
            let preview = Self.firstMeaningfulLine(res.combinedOutput, fallback: res.exitCode == 0 ? "Done (exit 0)" : "Exit \(res.exitCode)")
            showToast(preview, isError: res.exitCode != 0)
        }
    }

    func updateAppBundle() {
        openURL(CowshDocs.releases)
        showToast("Opened Cowsh Releases to download the latest Cowsh.app")
    }
}
