import AppKit
import Darwin
import Foundation
import ServiceManagement
import SwiftUI
import UserNotifications

struct ProcessResult: Sendable {
    let exitCode: Int32
    let stdout: String
    let stderr: String

    var combinedOutput: String {
        let out = stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        let err = stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        if out.isEmpty { return err }
        if err.isEmpty { return out }
        return out + "\n" + err
    }
}

private final class DataBox: @unchecked Sendable {
    static let maxBytes = 16 * 1024 * 1024
    private let lock = NSLock()
    private var data = Data()
    private var truncated = false

    func append(_ chunk: Data) {
        lock.lock()
        let remaining = Self.maxBytes - data.count
        if remaining > 0 {
            if chunk.count <= remaining {
                data.append(chunk)
            } else {
                data.append(chunk.prefix(remaining))
                truncated = true
            }
        } else {
            truncated = true
        }
        lock.unlock()
    }

    func snapshot() -> Data {
        lock.lock()
        let copy = data
        let wasTruncated = truncated
        lock.unlock()
        if wasTruncated {
            let notice = Data("\n... [output truncated at 16 MiB] ...\n".utf8)
            var out = copy
            out.append(notice)
            return out
        }
        return copy
    }
}

private final class IncrementalUTF8Decoder: @unchecked Sendable {
    private var pending = Data()

    func feed(_ chunk: Data) -> String {
        guard !chunk.isEmpty else { return "" }
        pending.append(chunk)
        let (text, remainder) = Self.decodeCompletePrefix(pending)
        pending = remainder
        return text
    }

    func flush() -> String {
        guard !pending.isEmpty else { return "" }
        let text = String(decoding: pending, as: UTF8.self)
        pending.removeAll(keepingCapacity: false)
        return text
    }

    private static func decodeCompletePrefix(_ data: Data) -> (String, Data) {
        let bytes = [UInt8](data)
        let count = bytes.count
        var tailStart = count
        // Walk back up to 3 bytes looking for an incomplete UTF-8 lead byte.
        let backLimit = min(3, count)
        if backLimit > 0 {
            for back in 1...backLimit {
                let idx = count - back
                let b = bytes[idx]
                if (b & 0xC0) == 0x80 {
                    continue
                }
                let expectedLen: Int
                if (b & 0xE0) == 0xC0 { expectedLen = 2 }
                else if (b & 0xF0) == 0xE0 { expectedLen = 3 }
                else if (b & 0xF8) == 0xF0 { expectedLen = 4 }
                else { expectedLen = 1 }
                if count - idx < expectedLen {
                    tailStart = idx
                }
                break
            }
        }
        if tailStart == count {
            return (String(decoding: bytes, as: UTF8.self), Data())
        }
        let head = tailStart > 0 ? String(decoding: bytes[0..<tailStart], as: UTF8.self) : ""
        return (head, Data(bytes[tailStart..<count]))
    }
}

private final class ActiveProcessRegistry: @unchecked Sendable {
    static let shared = ActiveProcessRegistry()
    private let lock = NSLock()
    private var processes: [ObjectIdentifier: Process] = [:]

    func register(_ process: Process) {
        lock.lock()
        processes[ObjectIdentifier(process)] = process
        lock.unlock()
    }

    func unregister(_ process: Process) {
        lock.lock()
        processes.removeValue(forKey: ObjectIdentifier(process))
        lock.unlock()
    }

    func terminateAll() {
        lock.lock()
        let active = Array(processes.values)
        lock.unlock()
        for proc in active where proc.isRunning {
            proc.terminate()
        }
    }
}

private final class StreamDoneFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var finished = false

    func finishOnce(_ action: () -> Void) {
        lock.lock()
        let shouldRun = !finished
        finished = true
        lock.unlock()
        if shouldRun {
            action()
        }
    }
}

enum ProcessRunner {
    static func terminateAllActive() {
        ActiveProcessRegistry.shared.terminateAll()
    }

    static func run(executable: String, arguments: [String], extraEnv: [String: String] = [:]) async -> ProcessResult {
        await Task.detached(priority: .userInitiated) {
            runSync(executable: executable, arguments: arguments, extraEnv: extraEnv, onChunk: nil)
        }.value
    }

    static func runStreaming(
        executable: String,
        arguments: [String],
        extraEnv: [String: String] = [:],
        onChunk: @escaping @Sendable (String) -> Void
    ) async -> ProcessResult {
        await Task.detached(priority: .userInitiated) {
            runSync(executable: executable, arguments: arguments, extraEnv: extraEnv, onChunk: onChunk)
        }.value
    }

    private static func runSync(
        executable: String,
        arguments: [String],
        extraEnv: [String: String],
        onChunk: (@Sendable (String) -> Void)?
    ) -> ProcessResult {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments

        var env = ProcessInfo.processInfo.environment
        let defaultPath = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        if let existing = env["PATH"], !existing.isEmpty {
            env["PATH"] = existing + ":" + defaultPath
        } else {
            env["PATH"] = defaultPath
        }
        for (k, v) in extraEnv {
            env[k] = v
        }
        process.environment = env

        let outPipe = Pipe()
        let errPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = errPipe

        let outBox = DataBox()
        let errBox = DataBox()
        let group = DispatchGroup()
        let chunkQueue = DispatchQueue(label: "in.suhaib.cowsh.process-chunks")
        let outDone = StreamDoneFlag()
        let errDone = StreamDoneFlag()
        let outDecoder = IncrementalUTF8Decoder()
        let errDecoder = IncrementalUTF8Decoder()

        if let onChunk {
            group.enter()
            outPipe.fileHandleForReading.readabilityHandler = { handle in
                let chunk = handle.availableData
                if chunk.isEmpty {
                    outDone.finishOnce {
                        handle.readabilityHandler = nil
                        chunkQueue.sync {
                            let tail = outDecoder.flush()
                            if !tail.isEmpty { onChunk(tail) }
                        }
                        group.leave()
                    }
                    return
                }
                outBox.append(chunk)
                chunkQueue.sync {
                    let text = outDecoder.feed(chunk)
                    if !text.isEmpty { onChunk(text) }
                }
            }
            group.enter()
            errPipe.fileHandleForReading.readabilityHandler = { handle in
                let chunk = handle.availableData
                if chunk.isEmpty {
                    errDone.finishOnce {
                        handle.readabilityHandler = nil
                        chunkQueue.sync {
                            let tail = errDecoder.flush()
                            if !tail.isEmpty { onChunk(tail) }
                        }
                        group.leave()
                    }
                    return
                }
                errBox.append(chunk)
                chunkQueue.sync {
                    let text = errDecoder.feed(chunk)
                    if !text.isEmpty { onChunk(text) }
                }
            }
        }

        do {
            try process.run()
            ActiveProcessRegistry.shared.register(process)
        } catch {
            outDone.finishOnce {
                outPipe.fileHandleForReading.readabilityHandler = nil
                if onChunk != nil { group.leave() }
            }
            errDone.finishOnce {
                errPipe.fileHandleForReading.readabilityHandler = nil
                if onChunk != nil { group.leave() }
            }
            try? outPipe.fileHandleForWriting.close()
            try? errPipe.fileHandleForWriting.close()
            try? outPipe.fileHandleForReading.close()
            try? errPipe.fileHandleForReading.close()
            return ProcessResult(
                exitCode: -1,
                stdout: "",
                stderr: "Failed to launch \(executable): \(error.localizedDescription)"
            )
        }
        defer {
            ActiveProcessRegistry.shared.unregister(process)
            try? outPipe.fileHandleForReading.close()
            try? errPipe.fileHandleForReading.close()
        }
        // Close parent copies of write ends so EOF arrives promptly once the child exits.
        try? outPipe.fileHandleForWriting.close()
        try? errPipe.fileHandleForWriting.close()

        if onChunk != nil {
            process.waitUntilExit()
            // Wait for EOF handlers to finish draining before clearing handlers.
            _ = group.wait(timeout: .now() + 2.0)
            outDone.finishOnce {
                outPipe.fileHandleForReading.readabilityHandler = nil
                let rem = outPipe.fileHandleForReading.availableData
                if !rem.isEmpty {
                    outBox.append(rem)
                    chunkQueue.sync {
                        let text = outDecoder.feed(rem)
                        if !text.isEmpty { onChunk?(text) }
                    }
                }
                chunkQueue.sync {
                    let tail = outDecoder.flush()
                    if !tail.isEmpty { onChunk?(tail) }
                }
                group.leave()
            }
            errDone.finishOnce {
                errPipe.fileHandleForReading.readabilityHandler = nil
                let rem = errPipe.fileHandleForReading.availableData
                if !rem.isEmpty {
                    errBox.append(rem)
                    chunkQueue.sync {
                        let text = errDecoder.feed(rem)
                        if !text.isEmpty { onChunk?(text) }
                    }
                }
                chunkQueue.sync {
                    let tail = errDecoder.flush()
                    if !tail.isEmpty { onChunk?(tail) }
                }
                group.leave()
            }
            group.wait()
        } else {
            group.enter()
            DispatchQueue.global(qos: .userInitiated).async {
                while true {
                    let chunk = outPipe.fileHandleForReading.availableData
                    if chunk.isEmpty { break }
                    outBox.append(chunk)
                }
                group.leave()
            }
            group.enter()
            DispatchQueue.global(qos: .userInitiated).async {
                while true {
                    let chunk = errPipe.fileHandleForReading.availableData
                    if chunk.isEmpty { break }
                    errBox.append(chunk)
                }
                group.leave()
            }
            process.waitUntilExit()
            group.wait()
        }

        let stdout = String(decoding: outBox.snapshot(), as: UTF8.self)
        let stderr = String(decoding: errBox.snapshot(), as: UTF8.self)
        return ProcessResult(exitCode: process.terminationStatus, stdout: stdout, stderr: stderr)
    }

    private static func parseVersionToken(from text: String) -> String? {
        for token in text.split(whereSeparator: { $0.isWhitespace }) {
            let clean = token.trimmingCharacters(in: CharacterSet(charactersIn: "vV"))
                .split(separator: "-").first.map(String.init) ?? ""
            let parts = clean.split(separator: ".")
            if parts.count >= 2 && parts.allSatisfy({ Int($0) != nil }) {
                return clean
            }
        }
        return nil
    }

    static func isVersion(_ remote: String, newerThan local: String) -> Bool {
        func parseParts(_ v: String) -> [Int] {
            let stripped = v.trimmingCharacters(in: CharacterSet(charactersIn: "vV "))
                .split(separator: "-").first.map(String.init) ?? ""
            return stripped.split(separator: ".").compactMap { Int($0) }
        }
        let r = parseParts(remote)
        let l = parseParts(local)
        guard !r.isEmpty && !l.isEmpty else { return false }
        let count = max(r.count, l.count)
        for i in 0..<count {
            let rv = i < r.count ? r[i] : 0
            let lv = i < l.count ? l[i] : 0
            if rv != lv { return rv > lv }
        }
        return false
    }

    static func locateCowshBinary() async -> String? {
        let fm = FileManager.default

        if let envBin = ProcessInfo.processInfo.environment["COWSH_BIN"], !envBin.isEmpty,
           fm.isExecutableFile(atPath: envBin) {
            return envBin
        }

        let bundled = Bundle.main.resourceURL?.appendingPathComponent("cowsh").path
        let bundledExists = bundled.map { fm.isExecutableFile(atPath: $0) } ?? false

        var systemCandidates: [String] = [
            "/opt/homebrew/bin/cowsh",
            "/usr/local/bin/cowsh",
            fm.homeDirectoryForCurrentUser.appendingPathComponent(".cargo/bin/cowsh").path,
        ]
        let bundleDir = Bundle.main.bundleURL.deletingLastPathComponent()
        systemCandidates.append(bundleDir.deletingLastPathComponent().appendingPathComponent("target/release/cowsh").path)

        var firstSystem = systemCandidates.first { fm.isExecutableFile(atPath: $0) }
        if firstSystem == nil {
            let which = await run(executable: "/usr/bin/which", arguments: ["cowsh"])
            if which.exitCode == 0 {
                let found = which.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
                if !found.isEmpty, fm.isExecutableFile(atPath: found) {
                    firstSystem = found
                }
            }
        }

        if let bundled, bundledExists {
            // Prefer bundled CLI when versions match or system is older; allow newer upgraded CLI.
            if let sys = firstSystem, sys != bundled {
                let bRes = await run(executable: bundled, arguments: ["--version"])
                let sRes = await run(executable: sys, arguments: ["--version"])
                if bRes.exitCode == 0, sRes.exitCode == 0,
                   let bVer = parseVersionToken(from: bRes.stdout),
                   let sVer = parseVersionToken(from: sRes.stdout),
                   isVersion(sVer, newerThan: bVer) {
                    return sys
                }
            }
            return bundled
        }

        return firstSystem
    }
}

private enum TelemetryInspector {
    static func readHostMemory() -> HostMemoryInfo {
        let total = ProcessInfo.processInfo.physicalMemory
        let hostPort = mach_host_self()
        defer { mach_port_deallocate(mach_task_self_, hostPort) }
        var stats = vm_statistics64()
        var count = mach_msg_type_number_t(MemoryLayout<vm_statistics64_data_t>.stride / MemoryLayout<integer_t>.stride)
        let kr = withUnsafeMutablePointer(to: &stats) { ptr in
            ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { intPtr in
                host_statistics64(hostPort, HOST_VM_INFO64, intPtr, &count)
            }
        }
        guard kr == KERN_SUCCESS else {
            return HostMemoryInfo(totalBytes: total, usedBytes: 0)
        }
        let pageSize = UInt64(vm_kernel_page_size)
        let active = UInt64(stats.active_count) * pageSize
        let wired = UInt64(stats.wire_count) * pageSize
        let compressed = UInt64(stats.compressor_page_count) * pageSize
        let used = min(total, active + wired + compressed)
        return HostMemoryInfo(totalBytes: total, usedBytes: used)
    }

    static func scanCowshProcesses() async -> [CowshProcessInfo] {
        let res = await ProcessRunner.run(
            executable: "/bin/ps",
            arguments: ["-axo", "pid=,ppid=,pcpu=,rss=,etime=,args="]
        )
        guard res.exitCode == 0 else { return [] }

        let myPid = ProcessInfo.processInfo.processIdentifier
        var results: [CowshProcessInfo] = []

        for rawLine in res.stdout.split(separator: "\n") {
            let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
            guard !trimmed.isEmpty else { continue }

            let fields = trimmed.split(maxSplits: 5, omittingEmptySubsequences: true, whereSeparator: { $0 == " " || $0 == "\t" })
            guard fields.count == 6 else { continue }

            guard let pid = Int32(fields[0]), pid > 0,
                  let ppid = Int32(fields[1]),
                  let cpu = Double(fields[2]),
                  let rssKB = UInt64(fields[3]) else {
                continue
            }
            if pid == myPid { continue }

            let elapsed = String(fields[4])
            let args = String(fields[5])

            if args.contains("Cowsh.app/Contents/MacOS/Cowsh") || args.hasPrefix("/bin/ps ") {
                continue
            }

            let firstToken = args.split(maxSplits: 1, whereSeparator: { $0 == " " || $0 == "\t" }).first.map(String.init) ?? ""
            let baseName = URL(fileURLWithPath: firstToken).lastPathComponent
            guard baseName == "cowsh" else { continue }

            if args.contains("pool status") || args.contains("--version") || args.contains("shim list") || args.contains("ide list") {
                continue
            }

            let (role, summary) = classifyProcess(args: args)
            results.append(CowshProcessInfo(
                pid: pid,
                ppid: ppid,
                cpuPercent: cpu,
                rssBytes: rssKB * 1024,
                elapsed: elapsed,
                role: role,
                summary: summary,
                commandLine: args
            ))
        }

        return results.sorted { lhs, rhs in
            if lhs.rssBytes != rhs.rssBytes { return lhs.rssBytes > rhs.rssBytes }
            return lhs.cpuPercent > rhs.cpuPercent
        }
    }

    private static func classifyProcess(args: String) -> (CowshProcessRole, String) {
        if args.contains("__pool-worker") || args.contains("pool __worker") || args.contains("__worker") {
            return (.poolWorker, "Warm pool VM worker")
        }
        if args.contains("__pool-coordinator") || args.contains("pool start") || args.contains("pool __daemon") || args.contains("pool ") {
            return (.warmPool, "Warm pool coordinator")
        }
        if args.contains("app launch") || args.contains("--gui") {
            if let range = args.range(of: "app launch ") {
                let tail = String(args[range.upperBound...]).split(separator: " ").first.map(String.init) ?? "Linux App"
                return (.guiApp, "App: \(tail)")
            }
            return (.guiApp, "Linux GUI session")
        }
        if args.contains("ide ") {
            return (.ideSession, "IDE SSH session")
        }
        if args.contains("apt ") || args.contains("apk ") || args.contains("dnf ") || args.contains("flatpak ") {
            return (.other, "Package manager task")
        }
        return (.shell, "Interactive VM / command")
    }

    private static func processStillMatchesCowsh(pid: Int32, expectedCommandLine: String?) -> Bool {
        guard pid > 0 else { return false }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/bin/ps")
        proc.arguments = ["-p", "\(pid)", "-o", "args="]
        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = Pipe()
        do {
            try proc.run()
        } catch {
            return false
        }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()
        guard proc.terminationStatus == 0 else { return false }
        let args = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !args.isEmpty, !args.contains("Cowsh.app/Contents/MacOS/Cowsh") else { return false }
        let firstToken = args.split(maxSplits: 1, whereSeparator: { $0 == " " || $0 == "\t" }).first.map(String.init) ?? ""
        guard URL(fileURLWithPath: firstToken).lastPathComponent == "cowsh" else { return false }
        if let expected = expectedCommandLine, !expected.isEmpty, args != expected {
            return false
        }
        return true
    }

    static func terminateProcess(pid: Int32, force: Bool, expectedCommandLine: String? = nil) async -> Bool {
        await Task.detached(priority: .userInitiated) {
            guard pid > 0 else { return false }
            guard processStillMatchesCowsh(pid: pid, expectedCommandLine: expectedCommandLine) else {
                return false
            }
            let sig: Int32 = force ? SIGKILL : SIGTERM
            if kill(pid, sig) != 0 {
                return errno == ESRCH
            }
            if !force {
                usleep(350_000)
                if kill(pid, 0) == 0 && processStillMatchesCowsh(pid: pid, expectedCommandLine: expectedCommandLine) {
                    _ = kill(pid, SIGKILL)
                }
            }
            return true
        }.value
    }
}

private enum DiskInspector {
    static func directorySizes(at url: URL) -> (allocated: UInt64, logical: UInt64) {
        let fm = FileManager.default
        guard fm.fileExists(atPath: url.path) else { return (0, 0) }

        let keys: Set<URLResourceKey> = [
            .isRegularFileKey,
            .fileSizeKey,
            .totalFileAllocatedSizeKey,
            .fileAllocatedSizeKey,
        ]

        guard let enumerator = fm.enumerator(
            at: url,
            includingPropertiesForKeys: Array(keys),
            options: [.skipsHiddenFiles]
        ) else {
            return (0, 0)
        }

        var allocated: UInt64 = 0
        var logical: UInt64 = 0

        for case let fileURL as URL in enumerator {
            guard let values = try? fileURL.resourceValues(forKeys: keys),
                  values.isRegularFile == true else { continue }
            let alloc = values.totalFileAllocatedSize ?? values.fileAllocatedSize ?? values.fileSize ?? 0
            let size = values.fileSize ?? alloc
            allocated += UInt64(max(0, alloc))
            logical += UInt64(max(0, size))
        }
        return (allocated, logical)
    }

    static func resolveCowshHome() -> URL {
        if let envHome = ProcessInfo.processInfo.environment["COWSH_HOME"], !envHome.isEmpty {
            return URL(fileURLWithPath: envHome, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".cowsh", isDirectory: true)
    }

    static func readDefaultSnapshotName(cowshHome: URL) -> String {
        let defaultFile = cowshHome.appendingPathComponent("default-snapshot")
        if let raw = try? String(contentsOf: defaultFile, encoding: .utf8) {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty { return trimmed }
        }
        return "default"
    }

    static func readApps(cowshHome: URL) -> [LinuxAppInfo] {
        let appsFile = cowshHome.appendingPathComponent("apps/apps.json")
        guard let data = try? Data(contentsOf: appsFile) else { return [] }
        guard let decoded = try? JSONDecoder().decode([String: LinuxAppSpecDisk].self, from: data) else {
            return []
        }
        return decoded.values
            .map { spec in
                LinuxAppInfo(
                    slug: spec.slug,
                    name: spec.name,
                    comment: spec.comment ?? "",
                    snapshot: spec.snapshot ?? "default",
                    exec: spec.exec,
                    isGui: spec.gui ?? !(spec.terminal ?? false),
                    isTerminal: spec.terminal ?? false,
                    bundlePath: spec.bundlePath,
                    categories: spec.categories ?? []
                )
            }
            .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    static func readSnapshotsRaw(cowshHome: URL, defaultName: String) -> [(name: String, manifest: SnapshotManifestDisk?, allocated: UInt64, logical: UInt64, isDefault: Bool, structuralIssue: String?)] {
        let snapsDir = cowshHome.appendingPathComponent("snapshots", isDirectory: true)
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(
            at: snapsDir,
            includingPropertiesForKeys: [.isDirectoryKey],
            options: [.skipsHiddenFiles]
        ) else {
            return []
        }

        var results: [(String, SnapshotManifestDisk?, UInt64, UInt64, Bool, String?)] = []
        for entry in entries {
            guard (try? entry.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { continue }
            let name = entry.lastPathComponent
            let manifestURL = entry.appendingPathComponent("manifest.json")
            let manifest: SnapshotManifestDisk?
            var issue: String? = nil

            if !fm.fileExists(atPath: manifestURL.path) {
                manifest = nil
                issue = "Missing manifest.json"
            } else if let data = try? Data(contentsOf: manifestURL),
                      let decoded = try? JSONDecoder().decode(SnapshotManifestDisk.self, from: data) {
                manifest = decoded
            } else {
                manifest = nil
                issue = "Corrupt or unreadable manifest.json"
            }

            if issue == nil {
                let memURL = entry.appendingPathComponent("base.mem")
                let stateURL = entry.appendingPathComponent("base.state")
                let memSize = (try? memURL.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                let stateSize = (try? stateURL.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                if !fm.fileExists(atPath: memURL.path) || memSize <= 0 {
                    issue = "Missing or empty base.mem"
                } else if !fm.fileExists(atPath: stateURL.path) || stateSize <= 0 {
                    issue = "Missing or empty base.state"
                }
            }

            let sizes = directorySizes(at: entry)
            results.append((name, manifest, sizes.allocated, sizes.logical, name == defaultName, issue))
        }
        return results.sorted { lhs, rhs in
            if lhs.4 != rhs.4 { return lhs.4 }
            return lhs.0.localizedCaseInsensitiveCompare(rhs.0) == .orderedAscending
        }
    }

    static func cleanTmpDirectory(cowshHome: URL, includeKeptDisks: Bool = false) -> (removedCount: Int, reclaimedBytes: UInt64, skippedKeptCount: Int) {
        let tmpDir = cowshHome.appendingPathComponent("tmp", isDirectory: true)
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(
            at: tmpDir,
            includingPropertiesForKeys: [.isDirectoryKey, .totalFileAllocatedSizeKey, .fileSizeKey],
            options: []
        ) else {
            return (0, 0, 0)
        }

        var removed = 0
        var reclaimed: UInt64 = 0
        var skippedKept = 0
        for item in entries {
            let fileName = item.lastPathComponent
            let isDir = (try? item.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            // Never silently wipe user-kept --keep-disk clones or active staging files.
            if !includeKeptDisks && !isDir && fileName.hasPrefix("run-") && fileName.hasSuffix(".ext4") {
                skippedKept += 1
                continue
            }
            if fileName.contains(".staging") || fileName.hasSuffix(".lock") {
                continue
            }
            let size: UInt64
            if isDir {
                size = directorySizes(at: item).allocated
            } else {
                let vals = try? item.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
                size = UInt64(max(0, vals?.totalFileAllocatedSize ?? vals?.fileSize ?? 0))
            }
            do {
                try fm.removeItem(at: item)
                removed += 1
                reclaimed += size
            } catch {
                // Skip locked/in-use items
            }
        }
        return (removed, reclaimed, skippedKept)
    }

    static func readKeptClones(cowshHome: URL) -> [KeptCloneInfo] {
        let tmpDir = cowshHome.appendingPathComponent("tmp", isDirectory: true)
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(
            at: tmpDir,
            includingPropertiesForKeys: [.isRegularFileKey, .totalFileAllocatedSizeKey, .fileSizeKey, .contentModificationDateKey],
            options: [.skipsHiddenFiles]
        ) else {
            return []
        }

        var clones: [KeptCloneInfo] = []
        for item in entries where item.pathExtension.lowercased() == "ext4" {
            let vals = try? item.resourceValues(forKeys: [.isRegularFileKey, .totalFileAllocatedSizeKey, .fileSizeKey, .contentModificationDateKey])
            guard vals?.isRegularFile == true else { continue }
            let size = UInt64(max(0, vals?.totalFileAllocatedSize ?? vals?.fileSize ?? 0))
            clones.append(KeptCloneInfo(
                name: item.lastPathComponent,
                path: item.path,
                sizeBytes: size,
                modifiedAt: vals?.contentModificationDate
            ))
        }
        return clones.sorted { ($0.modifiedAt ?? .distantPast) > ($1.modifiedAt ?? .distantPast) }
    }
}

@MainActor
final class CowshStore: ObservableObject {
    @Published var cowshPath: String?
    @Published var cowshVersion: String = "Locating..."
    @Published var cowshHome: URL = DiskInspector.resolveCowshHome()
    @Published var defaultSnapshot: String = "default"
    @Published var snapshots: [SnapshotInfo] = []
    @Published var apps: [LinuxAppInfo] = []
    @Published var shims: [ShimInfo] = []
    @Published var ideSessions: [IdeSessionInfo] = []
    @Published var storage = StorageSummary()
    @Published var doctorOutput: String = ""

    // Live Performance & Processes
    @Published var runningProcesses: [CowshProcessInfo] = []
    @Published var hostMemory = HostMemoryInfo()
    @Published var perfHistory: [PerformanceSample] = []

    // App Search & Pre-flight Compatibility
    @Published var searchResults: [PackageSearchResult] = []
    @Published var isSearchingPackages = false
    @Published var lastSearchQuery: String = ""
    @Published var searchError: String? = nil
    @Published var preflightStatus: PackagePreflightStatus?
    @Published var isCheckingPreflight = false

    // Updates, Settings & Self-Healing
    private static let autoCheckUpdatesKey = "cowsh.autoCheckUpdates"
    private static let autoInstallUpdatesKey = "cowsh.autoInstallUpdates"
    private static let lastUpdateCheckKey = "cowsh.lastUpdateCheck"
    private static let preferredTerminalKey = "cowsh.preferredTerminal"
    private static let preferredEditorKey = "cowsh.preferredEditor"
    private static let telemetryIntervalKey = "cowsh.telemetryIntervalSeconds"
    private static let showDockIconKey = "cowsh.showDockIcon"
    private static let notificationsEnabledKey = "cowsh.notificationsEnabled"
    private static let onboardingDismissedKey = "cowsh.onboardingDismissed"
    private static let defaultPoolSizeKey = "cowsh.defaultPoolSize"

    @Published var autoCheckUpdates: Bool = true {
        didSet { UserDefaults.standard.set(autoCheckUpdates, forKey: Self.autoCheckUpdatesKey) }
    }
    @Published var autoInstallUpdates: Bool = false {
        didSet { UserDefaults.standard.set(autoInstallUpdates, forKey: Self.autoInstallUpdatesKey) }
    }
    @Published var preferredTerminal: PreferredTerminal = .terminal {
        didSet { UserDefaults.standard.set(preferredTerminal.rawValue, forKey: Self.preferredTerminalKey) }
    }
    @Published var preferredEditor: PreferredEditor = .cursor {
        didSet { UserDefaults.standard.set(preferredEditor.rawValue, forKey: Self.preferredEditorKey) }
    }
    @Published var telemetryIntervalSeconds: Double = 3.0 {
        didSet {
            UserDefaults.standard.set(telemetryIntervalSeconds, forKey: Self.telemetryIntervalKey)
            restartTelemetryTimer()
        }
    }
    @Published var showDockIcon: Bool = true {
        didSet {
            UserDefaults.standard.set(showDockIcon, forKey: Self.showDockIconKey)
            applyActivationPolicy()
        }
    }
    @Published var launchAtLogin: Bool = false
    @Published var notificationsEnabled: Bool = true {
        didSet {
            UserDefaults.standard.set(notificationsEnabled, forKey: Self.notificationsEnabledKey)
            if notificationsEnabled { requestNotificationPermission() }
        }
    }
    @Published var onboardingDismissed: Bool = false {
        didSet { UserDefaults.standard.set(onboardingDismissed, forKey: Self.onboardingDismissedKey) }
    }
    @Published var defaultPoolSize: Int = 2 {
        didSet { UserDefaults.standard.set(defaultPoolSize, forKey: Self.defaultPoolSizeKey) }
    }

    @Published var updateStatus: UpdateCheckStatus = .idle
    @Published var lastUpdateCheck: Date?
    @Published var updateNeedsTerminalFallback: Bool = false
    @Published var snapshotHealth: [String: SnapshotHealth] = [:]

    // Power Tools, Navigation & Command Palette state
    @Published var selectedTabRequest: SidebarTab? = nil
    @Published var showCommandPalette: Bool = false
    @Published var showOnboardingSheet: Bool = false
    @Published var matrixResults: [MatrixTargetResult] = []
    @Published var matrixRawOutput: String = ""
    @Published var buildOutput: String = ""
    @Published var benchmarkOutput: String = ""
    @Published var keptClones: [KeptCloneInfo] = []

    // Non-blocking concurrent jobs & UI state
    @Published var isRefreshing = false
    @Published var activeJobs: [BackgroundJob] = []
    @Published var toastMessage: String?
    @Published var toastIsError: Bool = false
    @Published var logs: [CommandLogEntry] = []

    nonisolated(unsafe) private var telemetryTimer: Timer?
    private var slowRefreshTicks = 0
    private var toastTask: Task<Void, Never>?
    private var isTelemetryBusy = false
    private var refreshGeneration: UInt64 = 0
    private var searchGeneration: UInt64 = 0
    private var preflightGeneration: UInt64 = 0
    private var isCheckingUpdates = false

    func isJobRunning(key: String) -> Bool {
        activeJobs.contains(where: { $0.key == key })
    }

    let hostCoreCount: Int = max(1, ProcessInfo.processInfo.activeProcessorCount)

    /// Raw sum of ps pcpu across all cowsh processes (100% = 1 core).
    var totalCowshCpuPercent: Double {
        runningProcesses.reduce(0.0) { $0 + $1.cpuPercent }
    }

    /// Equivalent number of host CPU cores currently used by cowsh.
    var totalCowshCoresUsed: Double {
        totalCowshCpuPercent / 100.0
    }

    /// Normalized percentage of total Mac CPU capacity (0...100%).
    var cowshMacCpuPercent: Double {
        min(100.0, totalCowshCpuPercent / Double(hostCoreCount))
    }

    var totalCowshRssBytes: UInt64 {
        runningProcesses.reduce(0) { $0 + $1.rssBytes }
    }

    var totalPoolPhysBytes: UInt64 {
        snapshots.compactMap(\.poolStatus).filter(\.running).reduce(0) { $0 + $1.totalPhysBytes }
    }

    var effectiveCowshMemoryBytes: UInt64 {
        max(totalCowshRssBytes, totalPoolPhysBytes)
    }

    var cowshMemorySharePercent: Double {
        guard hostMemory.totalBytes > 0 else { return 0 }
        return (Double(effectiveCowshMemoryBytes) / Double(hostMemory.totalBytes)) * 100.0
    }

    var activePoolCount: Int {
        snapshots.compactMap(\.poolStatus).filter(\.running).count
    }

    var totalReadyWorkers: Int {
        snapshots.compactMap(\.poolStatus).filter(\.running).reduce(0) { $0 + $1.ready }
    }

    var installedAppNamesLower: Set<String> {
        var set = Set<String>()
        for app in apps {
            set.insert(app.slug.lowercased())
            set.insert(app.name.lowercased())
        }
        return set
    }

    var parsedCurrentVersion: String? {
        let tokens = cowshVersion.split(whereSeparator: { $0.isWhitespace })
        for token in tokens {
            let clean = token.trimmingCharacters(in: CharacterSet(charactersIn: "vV")).split(separator: "-").first.map(String.init) ?? ""
            let parts = clean.split(separator: ".")
            if parts.count >= 2 && parts.allSatisfy({ Int($0) != nil }) {
                return clean
            }
        }
        return nil
    }

    var isUpdateAvailable: Bool {
        if case .updateAvailable = updateStatus { return true }
        return false
    }

    var availableUpdateVersion: String? {
        if case let .updateAvailable(_, latest, _) = updateStatus { return latest }
        return nil
    }

    var availableUpdateURL: URL {
        if case let .updateAvailable(_, _, url) = updateStatus { return url }
        return CowshDocs.releases
    }

    var isDefaultSnapshotMissing: Bool {
        !snapshots.isEmpty && !snapshots.contains(where: { $0.name == defaultSnapshot })
    }

    func effectiveHealth(for snap: SnapshotInfo) -> SnapshotHealth {
        if let tracked = snapshotHealth[snap.name] {
            if case .unknown = tracked, let issue = snap.structuralIssue {
                return .broken(issue)
            }
            return tracked
        }
        if let issue = snap.structuralIssue {
            return .broken(issue)
        }
        return .unknown
    }

    var brokenSnapshots: [SnapshotInfo] {
        snapshots.filter { effectiveHealth(for: $0).isBroken }
    }

    func runningProcess(for app: LinuxAppInfo) -> CowshProcessInfo? {
        let targetSlug = app.slug.lowercased()
        return runningProcesses.first { proc in
            guard proc.role == .guiApp else { return false }
            let tokens = proc.commandLine.split(whereSeparator: { $0 == " " || $0 == "\t" }).map(String.init)
            for i in 0..<(tokens.count - 2) {
                if tokens[i] == "app" && tokens[i + 1] == "launch" {
                    let candidate = tokens[i + 2] == "--" && i + 3 < tokens.count ? tokens[i + 3] : tokens[i + 2]
                    return candidate.lowercased() == targetSlug
                }
            }
            return false
        }
    }

    var shouldSuggestOnboarding: Bool {
        !onboardingDismissed && (cowshPath == nil || snapshots.isEmpty)
    }

    init() {
        let defaults = UserDefaults.standard
        if defaults.object(forKey: Self.autoCheckUpdatesKey) != nil {
            self.autoCheckUpdates = defaults.bool(forKey: Self.autoCheckUpdatesKey)
        }
        if defaults.object(forKey: Self.autoInstallUpdatesKey) != nil {
            self.autoInstallUpdates = defaults.bool(forKey: Self.autoInstallUpdatesKey)
        }
        if let ts = defaults.object(forKey: Self.lastUpdateCheckKey) as? Double, ts > 0 {
            self.lastUpdateCheck = Date(timeIntervalSince1970: ts)
        }
        if let rawTerm = defaults.string(forKey: Self.preferredTerminalKey),
           let parsedTerm = PreferredTerminal(rawValue: rawTerm) {
            self.preferredTerminal = parsedTerm
        }
        if let rawEditor = defaults.string(forKey: Self.preferredEditorKey),
           let parsedEditor = PreferredEditor(rawValue: rawEditor) {
            self.preferredEditor = parsedEditor
        }
        let savedInterval = defaults.double(forKey: Self.telemetryIntervalKey)
        if savedInterval >= 1.0 {
            self.telemetryIntervalSeconds = savedInterval
        }
        if defaults.object(forKey: Self.showDockIconKey) != nil {
            self.showDockIcon = defaults.bool(forKey: Self.showDockIconKey)
        }
        if defaults.object(forKey: Self.notificationsEnabledKey) != nil {
            self.notificationsEnabled = defaults.bool(forKey: Self.notificationsEnabledKey)
        }
        if defaults.object(forKey: Self.onboardingDismissedKey) != nil {
            self.onboardingDismissed = defaults.bool(forKey: Self.onboardingDismissedKey)
        }
        let savedPool = defaults.integer(forKey: Self.defaultPoolSizeKey)
        if savedPool >= 1 && savedPool <= 8 {
            self.defaultPoolSize = savedPool
        }
        self.launchAtLogin = (SMAppService.mainApp.status == .enabled)

        Task {
            applyActivationPolicy()
            if notificationsEnabled {
                requestNotificationPermission()
            }
            await refresh()
            await refreshTelemetry()
            if shouldSuggestOnboarding {
                showOnboardingSheet = true
            }
            if autoCheckUpdates {
                await checkForUpdates(silent: true, allowAutoInstall: true)
            }
        }
        restartTelemetryTimer()
    }

    func applyActivationPolicy() {
        NSApp.setActivationPolicy(showDockIcon ? .regular : .accessory)
    }

    func setLaunchAtLogin(_ enabled: Bool) {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            launchAtLogin = (SMAppService.mainApp.status == .enabled)
            showToast(launchAtLogin ? "Cowsh will launch at login" : "Disabled launch at login")
        } catch {
            launchAtLogin = (SMAppService.mainApp.status == .enabled)
            showToast("Login item update requires Cowsh.app in /Applications", isError: true)
        }
    }

    func requestNotificationPermission() {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    func sendBackgroundNotification(title: String, body: String) {
        guard notificationsEnabled, !NSApp.isActive else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        let req = UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(req) { _ in }
    }

    private func restartTelemetryTimer() {
        telemetryTimer?.invalidate()
        let interval = max(1.0, telemetryIntervalSeconds)
        let slowEvery = max(3, Int(round(30.0 / interval)))
        telemetryTimer = Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let hasVisibleWindow = NSApp.windows.contains(where: { $0.isVisible && !$0.isMiniaturized })
                guard hasVisibleWindow else { return }

                await self.refreshTelemetry()
                self.slowRefreshTicks += 1
                if self.slowRefreshTicks >= slowEvery {
                    self.slowRefreshTicks = 0
                    if !self.isRefreshing {
                        await self.refresh()
                    }
                    if self.autoCheckUpdates {
                        let stale = self.lastUpdateCheck.map { Date().timeIntervalSince($0) > 21_600 } ?? true
                        if stale && self.updateStatus != .checking {
                            await self.checkForUpdates(silent: true, allowAutoInstall: true)
                        }
                    }
                }
            }
        }
    }

    deinit {
        telemetryTimer?.invalidate()
    }

    func showToast(_ message: String, isError: Bool = false) {
        toastMessage = message
        toastIsError = isError
        toastTask?.cancel()
        toastTask = Task {
            try? await Task.sleep(nanoseconds: isError ? 6_000_000_000 : 4_000_000_000)
            if !Task.isCancelled {
                toastMessage = nil
            }
        }
    }

    func refreshTelemetry() async {
        guard !isTelemetryBusy else { return }
        isTelemetryBusy = true
        defer { isTelemetryBusy = false }

        let mem = TelemetryInspector.readHostMemory()
        let procs = await TelemetryInspector.scanCowshProcesses()

        hostMemory = mem
        runningProcesses = procs

        let rawCpu = procs.reduce(0.0) { $0 + $1.cpuPercent }
        let sample = PerformanceSample(
            timestamp: Date(),
            cpuPercent: min(100.0, rawCpu / Double(hostCoreCount)),
            ramBytes: max(procs.reduce(0) { $0 + $1.rssBytes }, totalPoolPhysBytes)
        )
        perfHistory.append(sample)
        if perfHistory.count > 30 {
            perfHistory.removeFirst(perfHistory.count - 30)
        }
    }

    func refresh() async {
        refreshGeneration &+= 1
        let gen = refreshGeneration
        isRefreshing = true
        defer {
            if gen == refreshGeneration {
                isRefreshing = false
            }
        }

        let home = DiskInspector.resolveCowshHome()
        let binary = await ProcessRunner.locateCowshBinary()
        guard gen == refreshGeneration else { return }

        cowshHome = home
        cowshPath = binary

        let diskState = await Task.detached(priority: .userInitiated) {
            let defName = DiskInspector.readDefaultSnapshotName(cowshHome: home)
            let rawSnaps = DiskInspector.readSnapshotsRaw(cowshHome: home, defaultName: defName)
            let appsList = DiskInspector.readApps(cowshHome: home)
            let cacheSize = DiskInspector.directorySizes(at: home.appendingPathComponent("cache")).allocated
            let tmpSize = DiskInspector.directorySizes(at: home.appendingPathComponent("tmp")).allocated
            let clones = DiskInspector.readKeptClones(cowshHome: home)
            return (defName, rawSnaps, appsList, cacheSize, tmpSize, clones)
        }.value
        guard gen == refreshGeneration else { return }

        defaultSnapshot = diskState.0
        apps = diskState.2
        keptClones = diskState.5

        var snapAllocated: UInt64 = 0
        var snapLogical: UInt64 = 0
        for item in diskState.1 {
            snapAllocated += item.allocated
            snapLogical += item.logical
        }
        storage = StorageSummary(
            snapshotsAllocatedBytes: snapAllocated,
            snapshotsLogicalBytes: snapLogical,
            cacheBytes: diskState.3,
            tmpBytes: diskState.4
        )

        var poolByName: [String: PoolStatus] = [:]
        if let binary {
            let verResult = await ProcessRunner.run(executable: binary, arguments: ["--version"])
            guard gen == refreshGeneration else { return }
            if verResult.exitCode == 0 {
                cowshVersion = verResult.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
            }

            let snapNames = diskState.1.map(\.name)
            await withTaskGroup(of: (String, PoolStatus?).self) { group in
                for snap in snapNames {
                    group.addTask {
                        let res = await ProcessRunner.run(executable: binary, arguments: ["pool", "status", snap, "--json"])
                        guard res.exitCode == 0,
                              let data = res.stdout.data(using: .utf8),
                              let parsed = try? JSONDecoder().decode(PoolStatus.self, from: data) else {
                            return (snap, nil)
                        }
                        return (snap, parsed)
                    }
                }
                for await (snap, status) in group {
                    if let status {
                        poolByName[snap] = status
                    }
                }
            }
            guard gen == refreshGeneration else { return }

            let shimRes = await ProcessRunner.run(executable: binary, arguments: ["shim", "list"])
            guard gen == refreshGeneration else { return }
            if shimRes.exitCode == 0 {
                shims = Self.parseShimList(shimRes.stdout)
            }

            let ideRes = await ProcessRunner.run(executable: binary, arguments: ["ide", "list"])
            guard gen == refreshGeneration else { return }
            if ideRes.exitCode == 0 {
                ideSessions = Self.parseIdeList(ideRes.stdout)
            }
        } else {
            cowshVersion = "Binary not found"
            shims = []
            ideSessions = []
        }

        snapshots = diskState.1.map { raw in
            let created: Date? = raw.manifest?.createdAtUnix.map { Date(timeIntervalSince1970: $0) }
            return SnapshotInfo(
                name: raw.name,
                ramBytes: raw.manifest?.ramSize ?? 0,
                diskLogicalBytes: raw.manifest?.diskSize ?? raw.logical,
                allocatedBytes: raw.allocated,
                vcpuCount: raw.manifest?.vcpuCount ?? 1,
                createdAt: created,
                isDefault: raw.isDefault,
                poolStatus: poolByName[raw.name],
                structuralIssue: raw.structuralIssue
            )
        }
        let validNames = Set(snapshots.map(\.name))
        snapshotHealth = snapshotHealth.filter { validNames.contains($0.key) }

        await refreshTelemetry()
    }

    private static func parseShimList(_ output: String) -> [ShimInfo] {
        var items: [ShimInfo] = []
        var seenHeader = false
        for rawLine in output.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if !seenHeader {
                if line.hasPrefix("ALIAS ") || line.hasPrefix("ALIAS\t") || line == "ALIAS" {
                    seenHeader = true
                }
                continue
            }
            if line.isEmpty || line.hasPrefix("---") || line.hasPrefix("Note:") || line.hasPrefix("Create one with:") {
                continue
            }
            let parts = line.split(maxSplits: 1, whereSeparator: { $0 == " " || $0 == "\t" })
            guard let first = parts.first else { continue }
            let alias = String(first)
            let detail = parts.count > 1 ? String(parts[1]).trimmingCharacters(in: .whitespaces) : ""
            items.append(ShimInfo(alias: alias, detail: detail))
        }
        return items
    }

    private static func parseIdeList(_ output: String) -> [IdeSessionInfo] {
        var items: [IdeSessionInfo] = []
        var seenHeader = false
        for rawLine in output.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if !seenHeader {
                if line.hasPrefix("NAME ") || line.hasPrefix("NAME\t") || line == "NAME" {
                    seenHeader = true
                }
                continue
            }
            if line.isEmpty || line.hasPrefix("---") || line.hasPrefix("Start one with:") {
                continue
            }
            let parts = line.split(maxSplits: 1, whereSeparator: { $0 == " " || $0 == "\t" })
            guard let first = parts.first else { continue }
            let name = String(first)
            let detail = parts.count > 1 ? String(parts[1]).trimmingCharacters(in: .whitespaces) : ""
            items.append(IdeSessionInfo(name: name, detail: detail))
        }
        return items
    }

    @discardableResult
    func runCowsh(
        key: String,
        title: String,
        kind: JobKind = .other,
        arguments: [String],
        autoRefresh: Bool = true,
        onOutputChunk: (@MainActor @Sendable (String) -> Void)? = nil
    ) async -> ProcessResult? {
        guard let binary = cowshPath else {
            showToast("cowsh binary not found in PATH", isError: true)
            return nil
        }

        let job = BackgroundJob(key: key, title: title, kind: kind)
        activeJobs.append(job)

        let entry = CommandLogEntry(command: "cowsh " + arguments.joined(separator: " "))
        let entryID = entry.id
        logs.insert(entry, at: 0)
        if logs.count > 60 {
            logs.removeLast(logs.count - 60)
        }

        let result = await ProcessRunner.runStreaming(executable: binary, arguments: arguments) { [weak self] chunk in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if let idx = self.logs.firstIndex(where: { $0.id == entryID }) {
                    self.logs[idx].output.append(chunk)
                    if self.logs[idx].output.count > 120_000 {
                        self.logs[idx].output = String(self.logs[idx].output.suffix(100_000))
                    }
                }
                onOutputChunk?(chunk)
            }
        }

        if let idx = logs.firstIndex(where: { $0.id == entryID }) {
            let finalOut = result.combinedOutput
            if !finalOut.isEmpty {
                logs[idx].output = finalOut
            }
            logs[idx].exitCode = result.exitCode
            logs[idx].isRunning = false
        }

        activeJobs.removeAll(where: { $0.id == job.id })

        let notifyKinds: Set<JobKind> = [.install, .distro, .update, .build, .matrix, .bench, .repair]
        if notifyKinds.contains(kind) {
            let statusWord = result.exitCode == 0 ? "Completed" : "Failed (exit \(result.exitCode))"
            sendBackgroundNotification(title: "Cowsh: \(statusWord)", body: title)
        }

        if autoRefresh {
            await refresh()
        }
        return result
    }

    // MARK: - Process Killing & Memory Release

    func killProcess(_ proc: CowshProcessInfo, force: Bool = false) async {
        let job = BackgroundJob(key: "kill:\(proc.pid)", title: "Stopping PID \(proc.pid)", kind: .cleanup)
        activeJobs.append(job)
        let ok = await TelemetryInspector.terminateProcess(pid: proc.pid, force: force, expectedCommandLine: proc.commandLine)
        let entry = CommandLogEntry(
            command: "kill -\(force ? "9" : "15") \(proc.pid) (\(proc.summary))",
            output: ok ? "Terminated PID \(proc.pid), released ~\(ByteFormat.compactMemory(proc.rssBytes))." : "Failed to terminate PID \(proc.pid).",
            exitCode: ok ? 0 : 1,
            isRunning: false
        )
        logs.insert(entry, at: 0)
        activeJobs.removeAll(where: { $0.id == job.id })
        await refresh()
        showToast(
            ok ? "Stopped \(proc.summary) (freed ~\(ByteFormat.compactMemory(proc.rssBytes)))" : "Could not stop PID \(proc.pid)",
            isError: !ok
        )
    }

    func killAllCowshProcesses() async {
        let beforeMem = effectiveCowshMemoryBytes
        let beforeCount = runningProcesses.count

        for snap in snapshots where snap.poolStatus?.running == true {
            _ = await runCowsh(key: "pool:\(snap.name)", title: "Stopping pool (\(snap.name))", kind: .pool, arguments: ["pool", "stop", snap.name], autoRefresh: false)
        }

        await refreshTelemetry()
        for proc in runningProcesses {
            _ = await TelemetryInspector.terminateProcess(pid: proc.pid, force: false, expectedCommandLine: proc.commandLine)
        }

        await refresh()
        if beforeCount == 0 && activePoolCount == 0 {
            showToast("No running cowsh processes to kill")
        } else {
            showToast("Stopped all cowsh processes (freed ~\(ByteFormat.compactMemory(beforeMem)))")
        }
    }

    func cleanMemory(stopIdeSessions: Bool = false) async {
        let runningPools = snapshots.filter { $0.poolStatus?.running == true }
        let beforeBytes = totalPoolPhysBytes

        if runningPools.isEmpty && (!stopIdeSessions || ideSessions.isEmpty) {
            showToast("Memory is already clean (no warm pools running)")
            return
        }

        for snap in runningPools {
            _ = await runCowsh(key: "pool:\(snap.name)", title: "Stopping pool (\(snap.name))", kind: .pool, arguments: ["pool", "stop", snap.name], autoRefresh: false)
        }

        if stopIdeSessions && !ideSessions.isEmpty {
            _ = await runCowsh(key: "ide:all", title: "Stopping IDE sessions", kind: .cleanup, arguments: ["ide", "down", "--all"], autoRefresh: false)
        }

        await refresh()
        let freed = beforeBytes > 0 ? " (freed ~\(ByteFormat.memory(beforeBytes)))" : ""
        showToast("Stopped \(runningPools.count) warm pool\(runningPools.count == 1 ? "" : "s")\(freed)")
    }

    func cleanDisk() async {
        let beforeReclaimable = storage.reclaimableBytes
        _ = await runCowsh(key: "cleanup:disk", title: "Pruning OCI cache", kind: .cleanup, arguments: ["cache", "prune"], autoRefresh: false)

        let home = cowshHome
        let tmpResult = await Task.detached(priority: .userInitiated) {
            DiskInspector.cleanTmpDirectory(cowshHome: home, includeKeptDisks: false)
        }.value

        let keptNote = tmpResult.skippedKeptCount > 0
            ? " Skipped \(tmpResult.skippedKeptCount) kept clone(s) (run-*.ext4); discard them from Snapshot Inspect."
            : ""
        let entry = CommandLogEntry(
            command: "clean ~/.cowsh/tmp",
            output: "Removed \(tmpResult.removedCount) temporary item(s), reclaimed \(ByteFormat.file(tmpResult.reclaimedBytes)).\(keptNote)",
            exitCode: 0,
            isRunning: false
        )
        logs.insert(entry, at: 0)

        await refresh()
        let reclaimed = beforeReclaimable >= storage.reclaimableBytes ? (beforeReclaimable - storage.reclaimableBytes) : tmpResult.reclaimedBytes
        if tmpResult.skippedKeptCount > 0 {
            showToast("Disk cleaned (reclaimed \(ByteFormat.file(reclaimed)), kept \(tmpResult.skippedKeptCount) clone(s))")
        } else {
            showToast("Disk cleaned (reclaimed \(ByteFormat.file(reclaimed)))")
        }
    }

    func cleanAll() async {
        await cleanMemory(stopIdeSessions: false)
        await cleanDisk()
        showToast("Memory and disk cleanup complete")
    }

    // MARK: - Package Search & Pre-flight Compatibility Check

    static func shellQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    private func resolvePackageSnapshot(for manager: PackageManagerChoice, requested: String?) -> String? {
        if let requested, !requested.isEmpty {
            return requested
        }
        let available = snapshots.map(\.name)
        if available.contains(manager.defaultDistro) {
            return manager.defaultDistro
        }
        switch manager {
        case .apt, .flatpak:
            if let match = available.first(where: {
                let lower = $0.lowercased()
                return lower.contains("debian") || lower.contains("ubuntu") || lower.contains("kali")
            }) {
                return match
            }
        case .apk:
            if let match = available.first(where: { $0.lowercased().contains("alpine") }) {
                return match
            }
        case .dnf:
            if let match = available.first(where: {
                let lower = $0.lowercased()
                return lower.contains("fedora") || lower.contains("rocky") || lower.contains("alma")
                    || lower.contains("centos") || lower.contains("amazon") || lower.contains("oracle")
            }) {
                return match
            }
        }
        return nil
    }

    func searchPackages(query: String, manager: PackageManagerChoice, snapshot: String?) async {
        searchGeneration &+= 1
        let gen = searchGeneration
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let binary = cowshPath else {
            searchResults = []
            lastSearchQuery = ""
            searchError = nil
            isSearchingPackages = false
            return
        }
        guard !trimmed.hasPrefix("-") else {
            searchResults = []
            lastSearchQuery = trimmed
            searchError = "Search query cannot start with '-'."
            isSearchingPackages = false
            return
        }

        isSearchingPackages = true
        lastSearchQuery = trimmed
        searchError = nil
        defer {
            if gen == searchGeneration {
                isSearchingPackages = false
            }
        }

        guard let targetSnap = resolvePackageSnapshot(for: manager, requested: snapshot) else {
            searchResults = []
            searchError = "No \(manager.defaultDistro) snapshot found yet. Add one in Snapshots, or click Install to auto-create it."
            return
        }

        let q = Self.shellQuote(trimmed)
        let guestCmd: String
        switch manager {
        case .apt:
            guestCmd = "if ! ls /var/lib/apt/lists/*_Packages* >/dev/null 2>&1; then apt-get update -qq >/dev/null 2>&1; fi; apt-cache search -- \(q) 2>/dev/null | head -n 40"
        case .apk:
            guestCmd = "apk search -v -- \(q) 2>/dev/null | head -n 40"
        case .dnf:
            guestCmd = "dnf search -q -- \(q) 2>/dev/null | head -n 40"
        case .flatpak:
            guestCmd = "flatpak search --columns=application,description -- \(q) 2>/dev/null | head -n 40"
        }

        let args = ["-d", targetSnap, "--net", "-c", guestCmd]
        let res = await ProcessRunner.run(executable: binary, arguments: args)
        guard gen == searchGeneration else { return }

        if res.exitCode != 0 && res.stdout.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            let errLine = res.stderr.split(separator: "\n").first.map(String.init) ?? "Search failed (exit \(res.exitCode))"
            searchResults = []
            searchError = errLine
            return
        }

        let installedSet = installedAppNamesLower
        var parsed: [PackageSearchResult] = []
        let apkVerRegex = try? NSRegularExpression(pattern: "-[0-9].*-r[0-9]+$")

        for rawLine in res.stdout.split(separator: "\n") {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            guard !line.isEmpty else { continue }

            switch manager {
            case .apt:
                if let sep = line.range(of: " - ") {
                    let pkg = String(line[..<sep.lowerBound]).trimmingCharacters(in: .whitespaces)
                    let desc = String(line[sep.upperBound...]).trimmingCharacters(in: .whitespaces)
                    if !pkg.isEmpty {
                        parsed.append(PackageSearchResult(name: pkg, summary: desc, manager: manager, isInstalled: installedSet.contains(pkg.lowercased())))
                    }
                }
            case .apk:
                if let sep = line.range(of: " - ") {
                    let full = String(line[..<sep.lowerBound]).trimmingCharacters(in: .whitespaces)
                    let desc = String(line[sep.upperBound...]).trimmingCharacters(in: .whitespaces)
                    let cleanPkg: String
                    if let regex = apkVerRegex {
                        let range = NSRange(full.startIndex..<full.endIndex, in: full)
                        let stripped = regex.stringByReplacingMatches(in: full, range: range, withTemplate: "")
                        cleanPkg = stripped.isEmpty ? full : stripped
                    } else {
                        cleanPkg = full
                    }
                    parsed.append(PackageSearchResult(name: cleanPkg, summary: desc, manager: manager, isInstalled: installedSet.contains(cleanPkg.lowercased())))
                }
            case .dnf:
                if line.hasPrefix("=") || line.hasPrefix("Last metadata") { continue }
                if let sep = line.range(of: " : ") {
                    let left = String(line[..<sep.lowerBound]).trimmingCharacters(in: .whitespaces)
                    let pkg = left.split(separator: ".").first.map(String.init) ?? left
                    let desc = String(line[sep.upperBound...]).trimmingCharacters(in: .whitespaces)
                    parsed.append(PackageSearchResult(name: pkg, summary: desc, manager: manager, isInstalled: installedSet.contains(pkg.lowercased())))
                }
            case .flatpak:
                let parts = line.split(separator: "\t", maxSplits: 1)
                if let first = parts.first {
                    let pkg = String(first).trimmingCharacters(in: .whitespaces)
                    let desc = parts.count > 1 ? String(parts[1]).trimmingCharacters(in: .whitespaces) : ""
                    if !pkg.isEmpty && pkg.lowercased() != "application id" {
                        parsed.append(PackageSearchResult(name: pkg, summary: desc, manager: manager, isInstalled: installedSet.contains(pkg.lowercased())))
                    }
                }
            }
        }

        var seen = Set<String>()
        searchResults = parsed.filter { seen.insert($0.name).inserted }
    }

    func checkPackageCompatibility(packageInput: String, manager: PackageManagerChoice, snapshot: String?) async {
        preflightGeneration &+= 1
        let gen = preflightGeneration
        let pkg = packageInput
            .split(whereSeparator: { $0.isWhitespace })
            .first
            .map(String.init) ?? ""
        guard !pkg.isEmpty else {
            preflightStatus = nil
            isCheckingPreflight = false
            return
        }
        guard !pkg.hasPrefix("-") else {
            preflightStatus = .notFound(packageName: pkg, reason: "Invalid package name (cannot start with '-').")
            isCheckingPreflight = false
            return
        }

        isCheckingPreflight = true
        defer {
            if gen == preflightGeneration {
                isCheckingPreflight = false
            }
        }

        if let known = AppCatalog.knownIncompatible[pkg.lowercased()] {
            preflightStatus = .incompatible(packageName: pkg, reason: known.reason, suggestion: known.suggestion)
            return
        }

        guard let binary = cowshPath else {
            preflightStatus = .notFound(packageName: pkg, reason: "cowsh binary not found.")
            return
        }

        guard let targetSnap = resolvePackageSnapshot(for: manager, requested: snapshot) else {
            preflightStatus = .notFound(
                packageName: pkg,
                reason: "No \(manager.defaultDistro) snapshot found yet to check against. Add one in the Snapshots tab first."
            )
            return
        }

        let q = Self.shellQuote(pkg)
        let guestCmd: String
        switch manager {
        case .apt:
            guestCmd = "if ! ls /var/lib/apt/lists/*_Packages* >/dev/null 2>&1; then apt-get update -qq >/dev/null 2>&1; fi; dpkg-query -W -f='${Status}\n' -- \(q) 2>/dev/null || true; echo '===COWSH_SEP==='; apt-cache show -- \(q) 2>/dev/null | awk 'NF==0{if(seen)exit; next} {seen=1; print}' | head -n 45"
        case .apk:
            guestCmd = "apk info -e -- \(q) >/dev/null 2>&1 && echo 'installed' || true; echo '===COWSH_SEP==='; apk info -a -- \(q) 2>/dev/null | head -n 30"
        case .dnf:
            guestCmd = "rpm -q -- \(q) >/dev/null 2>&1 && echo 'installed' || true; echo '===COWSH_SEP==='; dnf info -q -- \(q) 2>/dev/null | head -n 30"
        case .flatpak:
            guestCmd = "flatpak info -- \(q) >/dev/null 2>&1 && echo 'installed' || true; echo '===COWSH_SEP==='; flatpak search --columns=application,version,description -- \(q) 2>/dev/null | head -n 5"
        }

        let args = ["-d", targetSnap, "--net", "-c", guestCmd]
        let res = await ProcessRunner.run(executable: binary, arguments: args)
        guard gen == preflightGeneration else { return }
        let sections = res.stdout.components(separatedBy: "===COWSH_SEP===")
        let statusPart = sections.first?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let infoPart = sections.count > 1 ? sections[1].trimmingCharacters(in: .whitespacesAndNewlines) : ""
        let lowerStatus = statusPart.lowercased()
        let alreadyInstalled = manager == .apt
            ? lowerStatus == "install ok installed"
            : lowerStatus == "installed"

        if infoPart.isEmpty {
            preflightStatus = .notFound(
                packageName: pkg,
                reason: "Package '\(pkg)' was not found in \(manager.rawValue) repos on snapshot '\(targetSnap)'."
            )
            return
        }

        switch manager {
        case .apt:
            var arch = "arm64"
            var version = "available"
            var downloadSize: String?
            var installedSize: String?
            var summary = ""

            for line in infoPart.split(separator: "\n") {
                if line.hasPrefix("Architecture:") {
                    arch = line.replacingOccurrences(of: "Architecture:", with: "").trimmingCharacters(in: .whitespaces)
                } else if line.hasPrefix("Version:") {
                    version = line.replacingOccurrences(of: "Version:", with: "").trimmingCharacters(in: .whitespaces)
                } else if line.hasPrefix("Size:") {
                    let raw = line.replacingOccurrences(of: "Size:", with: "").trimmingCharacters(in: .whitespaces)
                    if let bytes = UInt64(raw) { downloadSize = ByteFormat.file(bytes) }
                } else if line.hasPrefix("Installed-Size:") {
                    let raw = line.replacingOccurrences(of: "Installed-Size:", with: "").trimmingCharacters(in: .whitespaces)
                    if let kb = UInt64(raw) { installedSize = ByteFormat.file(kb * 1024) }
                } else if line.hasPrefix("Description:") || line.hasPrefix("Description-en:") {
                    if let colon = line.firstIndex(of: ":") {
                        summary = String(line[line.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
                    }
                }
            }

            let lowerArch = arch.lowercased()
            if lowerArch != "arm64" && lowerArch != "all" && lowerArch != "aarch64" {
                preflightStatus = .incompatible(
                    packageName: pkg,
                    reason: "Package reports architecture '\(arch)', which is not compatible with Apple Silicon ARM64.",
                    suggestion: nil
                )
            } else {
                preflightStatus = .compatible(
                    packageName: pkg,
                    manager: manager,
                    arch: arch,
                    version: version,
                    downloadSize: downloadSize,
                    installedSize: installedSize,
                    summary: summary.isEmpty ? "Ready to install via apt" : summary,
                    alreadyInstalled: alreadyInstalled
                )
            }

        case .apk, .dnf, .flatpak:
            let firstLine = infoPart.split(separator: "\n").first.map(String.init) ?? "Available in \(manager.rawValue)"
            preflightStatus = .compatible(
                packageName: pkg,
                manager: manager,
                arch: "arm64",
                version: "available",
                downloadSize: nil,
                installedSize: nil,
                summary: firstLine,
                alreadyInstalled: alreadyInstalled
            )
        }
    }

    // MARK: - Warm Pool Controls

    func startPool(snapshot: String, size: Int) async {
        let res = await runCowsh(
            key: "pool:\(snapshot)",
            title: "Starting warm pool (\(snapshot))",
            kind: .pool,
            arguments: ["pool", "start", snapshot, "--size", "\(size)"]
        )
        if res?.exitCode == 0 {
            showToast("Warm pool started for \(snapshot) (\(size) workers)")
        } else {
            showToast("Failed to start pool for \(snapshot)", isError: true)
        }
    }

    func stopPool(snapshot: String) async {
        let res = await runCowsh(
            key: "pool:\(snapshot)",
            title: "Stopping warm pool (\(snapshot))",
            kind: .pool,
            arguments: ["pool", "stop", snapshot]
        )
        if res?.exitCode == 0 {
            showToast("Stopped warm pool for \(snapshot)")
        } else {
            showToast("Failed to stop pool for \(snapshot)", isError: true)
        }
    }

    // MARK: - Snapshot & Distro Controls

    func setDefaultSnapshot(_ name: String) async {
        let res = await runCowsh(key: "snap:default:\(name)", title: "Setting default snapshot", kind: .distro, arguments: ["snapshot", "default", name])
        if res?.exitCode == 0 {
            showToast("Default snapshot set to \(name)")
        }
    }

    static func firstMeaningfulLine(_ text: String, fallback: String) -> String {
        text.split(separator: "\n")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .first(where: { !$0.isEmpty }) ?? fallback
    }

    func verifySnapshot(_ name: String, showFeedback: Bool = true) async {
        snapshotHealth[name] = .checking
        let res = await runCowsh(
            key: "snap:verify:\(name)",
            title: "Verifying \(name)",
            kind: .repair,
            arguments: ["snapshot", "verify", name],
            autoRefresh: false
        )
        if res?.exitCode == 0 {
            snapshotHealth[name] = .healthy
            if showFeedback { showToast("Snapshot \(name) verified OK") }
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Snapshot verification failed")
            snapshotHealth[name] = .broken(reason)
            if showFeedback { showToast("Snapshot \(name) is broken: \(reason)", isError: true) }
        }
    }

    func verifyAllSnapshots() async {
        let snapNames = snapshots.map(\.name)
        guard !snapNames.isEmpty else {
            showToast("No snapshots to verify")
            return
        }
        let job = BackgroundJob(key: "snap:verify:all", title: "Verifying \(snapNames.count) snapshot(s)...", kind: .repair)
        activeJobs.append(job)
        defer { activeJobs.removeAll(where: { $0.id == job.id }) }

        var brokenCount = 0
        for name in snapNames {
            await verifySnapshot(name, showFeedback: false)
            if snapshotHealth[name]?.isBroken == true {
                brokenCount += 1
            }
        }
        await refresh()
        if brokenCount == 0 {
            showToast("All \(snapNames.count) snapshot(s) verified healthy")
        } else {
            showToast("\(brokenCount) of \(snapNames.count) snapshot(s) need repair", isError: true)
        }
    }

    func repairSnapshot(_ snap: SnapshotInfo) async {
        if snap.poolStatus?.running == true {
            _ = await runCowsh(
                key: "pool:\(snap.name)",
                title: "Stopping pool (\(snap.name))",
                kind: .pool,
                arguments: ["pool", "stop", snap.name],
                autoRefresh: false
            )
        }

        let res: ProcessResult?
        if snap.name == "default" {
            res = await runCowsh(
                key: "snap:repair:\(snap.name)",
                title: "Rebuilding default snapshot...",
                kind: .repair,
                arguments: ["freeze", "default", "--force"]
            )
        } else if let preset = snap.detectedPreset {
            res = await runCowsh(
                key: "snap:repair:\(snap.name)",
                title: "Rebuilding \(snap.name) (\(preset.displayName))...",
                kind: .repair,
                arguments: ["distro", "create", preset.rawValue, snap.name, "--force"]
            )
        } else {
            res = await runCowsh(
                key: "snap:rm:\(snap.name)",
                title: "Removing broken snapshot \(snap.name)",
                kind: .repair,
                arguments: ["snapshot", "rm", snap.name]
            )
            if res?.exitCode == 0 {
                snapshotHealth.removeValue(forKey: snap.name)
                showToast("Removed broken snapshot \(snap.name)")
            } else {
                showToast("Could not remove \(snap.name)", isError: true)
            }
            return
        }

        if res?.exitCode == 0 {
            snapshotHealth[snap.name] = .healthy
            showToast("Repaired snapshot \(snap.name)")
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Repair failed")
            snapshotHealth[snap.name] = .broken(reason)
            showToast("Repair failed for \(snap.name): \(reason)", isError: true)
        }
    }

    func resetDefaultSnapshot() async {
        let res = await runCowsh(
            key: "snap:default:reset",
            title: "Resetting default snapshot pointer",
            kind: .repair,
            arguments: ["snapshot", "default", "--reset"]
        )
        if res?.exitCode == 0 {
            showToast("Default snapshot pointer reset to default")
        } else {
            showToast("Failed to reset default snapshot pointer", isError: true)
        }
    }

    func rebuildBaseAndDefault() async {
        if snapshots.first(where: { $0.name == "default" })?.poolStatus?.running == true {
            _ = await runCowsh(
                key: "pool:default",
                title: "Stopping pool (default)",
                kind: .pool,
                arguments: ["pool", "stop", "default"],
                autoRefresh: false
            )
        }
        let res = await runCowsh(
            key: "snap:repair:default",
            title: "Rebuilding base default snapshot...",
            kind: .repair,
            arguments: ["freeze", "default", "--force"]
        )
        if res?.exitCode == 0 {
            snapshotHealth["default"] = .healthy
            showToast("Rebuilt default snapshot cleanly")
        } else {
            showToast("Rebuild of default snapshot failed (see Diagnostics)", isError: true)
        }
    }

    // MARK: - Auto-Update & Manual Update

    private static func isVersion(_ remote: String, newerThan local: String) -> Bool {
        ProcessRunner.isVersion(remote, newerThan: local)
    }

    func checkForUpdates(silent: Bool = false, allowAutoInstall: Bool = false) async {
        guard !isCheckingUpdates && updateStatus != .checking else { return }
        isCheckingUpdates = true
        updateStatus = .checking
        defer { isCheckingUpdates = false }
        let res = await ProcessRunner.run(
            executable: "/usr/bin/curl",
            arguments: [
                "-fsSLI",
                "--proto", "=https",
                "--proto-redir", "=https",
                "--max-redirs", "5",
                "--connect-timeout", "10",
                "--max-time", "30",
                "-H", "Cache-Control: no-cache",
                "-o", "/dev/null",
                "-w", "%{url_effective}",
                CowshDocs.latestRelease.absoluteString,
            ]
        )

        let now = Date()
        lastUpdateCheck = now
        UserDefaults.standard.set(now.timeIntervalSince1970, forKey: Self.lastUpdateCheckKey)

        guard res.exitCode == 0 else {
            let msg = Self.firstMeaningfulLine(res.stderr, fallback: "Could not reach GitHub releases")
            updateStatus = .failed(msg)
            if !silent { showToast("Update check failed: \(msg)", isError: true) }
            return
        }

        let effectiveURL = res.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        let expectedPrefix = "https://github.com/suhaibbinyounis/cowsh/releases/tag/"
        guard effectiveURL.hasPrefix(expectedPrefix) else {
            updateStatus = .failed("Unexpected release redirect URL")
            if !silent { showToast("Unexpected update redirect URL", isError: true) }
            return
        }
        let tagTail = String(effectiveURL.dropFirst(expectedPrefix.count))
        let rawTag = tagTail.split(whereSeparator: { $0 == "?" || $0 == "#" }).first.map(String.init) ?? ""
        guard !rawTag.isEmpty, !rawTag.contains("/") else {
            updateStatus = .failed("Could not determine latest release tag")
            if !silent { showToast("Could not parse latest cowsh release", isError: true) }
            return
        }

        let latestClean = rawTag.trimmingCharacters(in: CharacterSet(charactersIn: "vV"))
        let currentClean = parsedCurrentVersion ?? cowshVersion
        let releaseURL = URL(string: effectiveURL) ?? CowshDocs.releases

        if let parsedLocal = parsedCurrentVersion, Self.isVersion(latestClean, newerThan: parsedLocal) {
            updateStatus = .updateAvailable(current: "v\(parsedLocal)", latest: rawTag, releaseURL: releaseURL)
            if allowAutoInstall && autoInstallUpdates && !isJobRunning(key: "cowsh:update") {
                showToast("Auto-installing cowsh \(rawTag)...")
                await updateCowsh(refresh: false, force: false)
            } else if !silent {
                showToast("Cowsh \(rawTag) is available!")
            }
        } else {
            let displayCurrent = parsedCurrentVersion.map { "v\($0)" } ?? currentClean
            updateStatus = .upToDate(current: displayCurrent, latest: rawTag)
            if !silent {
                showToast("cowsh \(displayCurrent) is up to date")
            }
        }
    }

    func updateCowsh(refresh: Bool = false, force: Bool = false) async {
        var args = ["update"]
        if refresh { args.append("--refresh") }
        if force { args.append("--force") }

        updateNeedsTerminalFallback = false
        let res = await runCowsh(
            key: "cowsh:update",
            title: refresh ? "Updating cowsh & refreshing base..." : "Updating cowsh...",
            kind: .update,
            arguments: args
        )
        if res?.exitCode == 0 {
            updateNeedsTerminalFallback = false
            await checkForUpdates(silent: true, allowAutoInstall: false)
            showToast(refresh ? "Updated cowsh and refreshed base snapshot" : "Updated cowsh to \(cowshVersion)")
        } else {
            let combined = (res?.combinedOutput ?? "").lowercased()
            if combined.contains("sudo") || combined.contains("permission denied") || combined.contains("terminal") || combined.contains("homebrew") {
                updateNeedsTerminalFallback = true
                showToast("Update needs Terminal permission (click Update in Terminal)", isError: true)
            } else {
                let errLine = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "Update failed")
                showToast("Update failed: \(errLine)", isError: true)
            }
        }
    }

    func updateCowshInTerminal(refresh: Bool = false) {
        let bin = cowshPath ?? "cowsh"
        let flag = refresh ? " --refresh" : ""
        let cmd = "\(Self.shellQuote(bin)) update\(flag)"
        launchInPreferredTerminal(cmd, toastLabel: "Opened cowsh update in \(preferredTerminal.displayName)")
    }

    func removeSnapshot(_ name: String) async {
        let res = await runCowsh(key: "snap:rm:\(name)", title: "Removing \(name)", kind: .distro, arguments: ["snapshot", "rm", name])
        if res?.exitCode == 0 {
            showToast("Removed snapshot \(name)")
        } else {
            showToast("Could not remove \(name)", isError: true)
        }
    }

    func createDistro(
        distro: DistroPreset,
        customName: String = "",
        force: Bool = false,
        memoryMb: Int? = nil,
        diskSizeMb: Int? = nil,
        cpus: Int? = nil
    ) async {
        let trimmed = customName.trimmingCharacters(in: .whitespacesAndNewlines)
        let targetName = trimmed.isEmpty ? distro.rawValue : trimmed
        var args = ["distro", "create", distro.rawValue]
        if !trimmed.isEmpty {
            args.append(trimmed)
        }
        if let memoryMb {
            args.append(contentsOf: ["-m", "\(memoryMb)"])
        }
        if let diskSizeMb {
            args.append(contentsOf: ["--disk-size", "\(diskSizeMb)"])
        }
        if let cpus {
            args.append(contentsOf: ["--cpus", "\(cpus)"])
        }
        if force {
            args.append("--force")
        }
        var res = await runCowsh(
            key: "distro:\(distro.rawValue)",
            title: "Creating \(distro.displayName) (\(targetName))...",
            kind: .distro,
            arguments: args
        )

        // Fallback to `cowsh freeze --image` if the installed CLI predates a newer preset
        if let firstRes = res, firstRes.exitCode != 0,
           firstRes.combinedOutput.lowercased().contains("unknown distro") {
            var freezeArgs = [
                "freeze", targetName,
                "--image", distro.ociImage,
                "--disk-size", "\(diskSizeMb ?? distro.defaultDiskMb)",
                "-m", "\(memoryMb ?? distro.defaultRamMb)",
                "--cpus", "\(cpus ?? 1)",
            ]
            if force {
                freezeArgs.append("--force")
            }
            res = await runCowsh(
                key: "distro:\(distro.rawValue)",
                title: "Pulling \(distro.displayName) (\(distro.ociImage))...",
                kind: .distro,
                arguments: freezeArgs
            )
        }

        if res?.exitCode == 0 {
            showToast("Created snapshot \(targetName)")
        } else {
            showToast("Failed to create \(targetName) (see Diagnostics)", isError: true)
        }
    }

    func createCustomOciSnapshot(name: String, imageRef: String, memoryMb: Int = 512, diskSizeMb: Int = 4096, cpus: Int = 1) async {
        let cleanName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanImage = imageRef.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanName.isEmpty, !cleanImage.isEmpty else {
            showToast("Snapshot name and OCI image reference are required", isError: true)
            return
        }
        let res = await runCowsh(
            key: "distro:oci:\(cleanName)",
            title: "Pulling \(cleanImage) as \(cleanName)...",
            kind: .distro,
            arguments: [
                "freeze", cleanName,
                "--image", cleanImage,
                "--disk-size", "\(diskSizeMb)",
                "-m", "\(memoryMb)",
                "--cpus", "\(cpus)",
            ]
        )
        if res?.exitCode == 0 {
            showToast("Created snapshot \(cleanName) from \(cleanImage)")
        } else {
            let reason = Self.firstMeaningfulLine(res?.combinedOutput ?? "", fallback: "OCI pull failed")
            showToast("Failed to create \(cleanName): \(reason)", isError: true)
        }
    }

    // MARK: - Linux Apps Controls

    func launchApp(_ app: LinuxAppInfo, extraArgs: [String] = []) async {
        guard let binary = cowshPath else {
            showToast("cowsh binary not found", isError: true)
            return
        }

        let cliArgs = ["app", "launch", app.slug] + extraArgs
        let displayCmd = "cowsh " + cliArgs.joined(separator: " ")
        let entry = CommandLogEntry(command: displayCmd, output: "Launching \(app.name)...", exitCode: nil, isRunning: true)
        logs.insert(entry, at: 0)
        showToast("Launching \(app.name)...")

        // Launch detached so Control Center stays responsive, while capturing any early crash/exit errors
        Task {
            let started = Date()
            let res = await ProcessRunner.run(executable: binary, arguments: cliArgs)
            let elapsed = Date().timeIntervalSince(started)

            if let idx = logs.firstIndex(where: { $0.id == entry.id }) {
                logs[idx].output = res.combinedOutput.isEmpty ? "Exited with code \(res.exitCode)" : res.combinedOutput
                logs[idx].exitCode = res.exitCode
                logs[idx].isRunning = false
            }

            if res.exitCode != 0 && elapsed < 10.0 {
                let firstErrorLine = res.combinedOutput
                    .split(separator: "\n")
                    .map { $0.trimmingCharacters(in: .whitespaces) }
                    .first(where: { !$0.isEmpty }) ?? "Exited with code \(res.exitCode)"
                showToast("\(app.name) failed to open: \(firstErrorLine). Try Diagnose or Repair.", isError: true)
            }
            await refreshTelemetry()
        }

        Task {
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            await refreshTelemetry()
        }
    }

    func diagnoseApp(_ app: LinuxAppInfo) async -> String {
        guard let binary = cowshPath else {
            return "cowsh binary not found."
        }
        let res = await ProcessRunner.run(executable: binary, arguments: ["app", "doctor", app.slug])
        let out = res.combinedOutput.trimmingCharacters(in: .whitespacesAndNewlines)
        return out.isEmpty ? "Diagnostics exited with status \(res.exitCode)." : out
    }

    func repairApp(_ app: LinuxAppInfo) async {
        let res = await runCowsh(
            key: "app:repair:\(app.slug)",
            title: "Repairing GUI runtime for \(app.name)",
            kind: .appAction,
            arguments: ["app", "repair", app.slug]
        )
        if res?.exitCode == 0 {
            showToast("Repaired GUI runtime for \(app.name)")
        }
    }

    func readAppLog(_ app: LinuxAppInfo, lines: Int = 120) async -> String {
        guard let binary = cowshPath else {
            return "cowsh binary not found."
        }
        let res = await ProcessRunner.run(
            executable: binary,
            arguments: ["app", "logs", app.slug, "--lines", "\(lines)"]
        )
        let out = res.combinedOutput.trimmingCharacters(in: .whitespacesAndNewlines)
        return out.isEmpty ? "No launch log recorded yet." : out
    }

    func clearAppLog(_ app: LinuxAppInfo) async {
        guard let binary = cowshPath else { return }
        _ = await ProcessRunner.run(executable: binary, arguments: ["app", "logs", app.slug, "--clear"])
        showToast("Cleared launch log for \(app.name)")
    }

    func resetApp(_ slug: String) async {
        let res = await runCowsh(key: "app:reset:\(slug)", title: "Resetting \(slug)", kind: .appAction, arguments: ["app", "reset", slug])
        if res?.exitCode == 0 {
            showToast("Reset state for \(slug)")
        }
    }

    func removeApp(_ slug: String) async {
        let res = await runCowsh(key: "app:rm:\(slug)", title: "Removing \(slug)", kind: .appAction, arguments: ["app", "rm", slug])
        if res?.exitCode == 0 {
            showToast("Removed \(slug)")
        }
    }

    func removeAllApps() async {
        let res = await runCowsh(key: "app:rm:all", title: "Uninstalling all Linux apps", kind: .appAction, arguments: ["app", "rm", "--all"])
        if res?.exitCode == 0 {
            showToast("Uninstalled all Linux apps")
        }
    }

    func syncApps(snapshot: String? = nil) async {
        var args = ["app", "sync"]
        if let snapshot, !snapshot.isEmpty {
            args.append(snapshot)
        }
        args.append("--prune")
        let res = await runCowsh(key: "app:sync", title: "Syncing Linux apps", kind: .appAction, arguments: args)
        if res?.exitCode == 0 {
            showToast("Synced Linux apps")
        }
    }

    func installLinuxApp(
        manager: PackageManagerChoice,
        packageInput: String,
        snapshot: String?,
        ephemeral: Bool = false,
        noHome: Bool = false
    ) async {
        let packages = packageInput
            .split(whereSeparator: { $0.isWhitespace })
            .map(String.init)
            .filter { !$0.isEmpty }
        guard !packages.isEmpty else { return }
        guard !packages.contains(where: { $0.hasPrefix("-") }) else {
            showToast("Invalid package name (cannot start with '-')", isError: true)
            return
        }

        let primary = packages[0].lowercased()
        var args: [String] = []
        if let snapshot, !snapshot.isEmpty, snapshot != defaultSnapshot {
            args.append(contentsOf: ["-d", snapshot])
        }
        args.append(manager.rawValue)
        args.append("install")
        if ephemeral {
            args.append("--ephemeral")
        }
        if noHome {
            args.append("--no-home")
        }
        args.append("--")
        args.append(contentsOf: packages)

        let res = await runCowsh(
            key: "install:\(primary)",
            title: "Installing \(packages.joined(separator: " "))...",
            kind: .install,
            arguments: args
        )
        if res?.exitCode == 0 {
            showToast("Installed \(packages.joined(separator: ", "))")
        } else {
            showToast("Install of \(primary) failed (see Diagnostics)", isError: true)
        }
    }

    // MARK: - Shims, IDE, Terminal, Docs & Doctor

    func removeShim(_ alias: String) async {
        let res = await runCowsh(key: "shim:rm:\(alias)", title: "Removing shim \(alias)", kind: .other, arguments: ["shim", "rm", alias])
        if res?.exitCode == 0 {
            showToast("Removed shim \(alias)")
        } else {
            showToast("Could not remove shim \(alias)", isError: true)
        }
    }

    func stopIdeSession(_ name: String) async {
        let res = await runCowsh(key: "ide:down:\(name)", title: "Stopping IDE session \(name)", kind: .other, arguments: ["ide", "down", name])
        if res?.exitCode == 0 {
            showToast("Stopped IDE session \(name)")
        } else {
            showToast("Could not stop IDE session \(name)", isError: true)
        }
    }

    func stopAllIdeSessions() async {
        let res = await runCowsh(key: "ide:down:all", title: "Stopping all IDE sessions", kind: .other, arguments: ["ide", "down", "--all"])
        if res?.exitCode == 0 {
            showToast("Stopped all IDE sessions")
        } else {
            showToast("Could not stop IDE sessions", isError: true)
        }
    }

    func runDoctor() async {
        let res = await runCowsh(key: "doctor", title: "Running cowsh doctor", kind: .other, arguments: ["doctor"], autoRefresh: false)
        if let res {
            doctorOutput = res.combinedOutput
            showToast(res.exitCode == 0 ? "Doctor checks passed" : "Doctor reported issues", isError: res.exitCode != 0)
        }
    }

    func openShell(snapshot: String? = nil) {
        var opts = ShellLaunchOptions()
        opts.snapshot = snapshot
        openShell(options: opts)
    }

    func openShell(options: ShellLaunchOptions) {
        let bin = cowshPath ?? "cowsh"
        var tokens = [Self.shellQuote(bin)]
        if let snap = options.snapshot, !snap.isEmpty {
            tokens.append("-d")
            tokens.append(Self.shellQuote(snap))
        }
        let hostMount = options.hostMountPath.trimmingCharacters(in: .whitespacesAndNewlines)
        if !hostMount.isEmpty {
            let guestMount = options.guestMountPath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? "/work"
                : options.guestMountPath.trimmingCharacters(in: .whitespacesAndNewlines)
            let suffix = options.mountReadOnly ? ":ro" : ""
            tokens.append("--mount")
            tokens.append(Self.shellQuote("\(hostMount):\(guestMount)\(suffix)"))
        }
        if options.persist {
            tokens.append("--persist")
        }
        if options.enableNet {
            tokens.append("--net")
        }
        let allowRules = options.netAllow
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        for rule in allowRules {
            tokens.append("--net-allow")
            tokens.append(Self.shellQuote(rule))
        }
        let ports = options.portForwards
            .split(whereSeparator: { $0 == "," || $0 == " " })
            .map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        for port in ports {
            tokens.append("-p")
            tokens.append(Self.shellQuote(port))
        }
        let initCmd = options.initialCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        if !initCmd.isEmpty {
            tokens.append("-c")
            tokens.append(Self.shellQuote(initCmd))
        }

        let cmd = tokens.joined(separator: " ")
        launchInPreferredTerminal(cmd, toastLabel: "Opened Linux shell in \(preferredTerminal.displayName)")
    }

    func launchInPreferredTerminal(_ command: String, toastLabel: String? = nil) {
        let terminal = preferredTerminal.isInstalled ? preferredTerminal : .terminal

        switch terminal {
        case .terminal:
            let script = """
            on run argv
                tell application "Terminal"
                    do script (item 1 of argv)
                    activate
                end tell
            end run
            """
            Task.detached {
                _ = await ProcessRunner.run(executable: "/usr/bin/osascript", arguments: ["-e", script, "--", command])
            }

        case .iterm2:
            let script = """
            on run argv
                tell application "iTerm"
                    activate
                    create window with default profile command (item 1 of argv)
                end tell
            end run
            """
            Task.detached {
                _ = await ProcessRunner.run(executable: "/usr/bin/osascript", arguments: ["-e", script, "--", command])
            }

        case .ghostty:
            Task.detached {
                _ = await ProcessRunner.run(
                    executable: "/usr/bin/open",
                    arguments: ["-na", "Ghostty", "--args", "-e", "/bin/zsh", "-lc", "\(command); exec /bin/zsh"]
                )
            }

        case .wezterm:
            Task.detached {
                _ = await ProcessRunner.run(
                    executable: "/usr/bin/open",
                    arguments: ["-na", "WezTerm", "--args", "start", "--", "/bin/zsh", "-lc", "\(command); exec /bin/zsh"]
                )
            }

        case .warp:
            let privateDir = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
                .appendingPathComponent("cowsh-warp-\(UUID().uuidString)", isDirectory: true)
            let dirPath = privateDir.path
            guard mkdir(dirPath, 0o700) == 0 else {
                showToast("Failed to create temporary Warp launcher directory", isError: true)
                return
            }
            let tmpScript = privateDir.appendingPathComponent("launch.command")
            let fd = Darwin.open(tmpScript.path, O_WRONLY | O_CREAT | O_EXCL, 0o700)
            guard fd >= 0 else {
                try? FileManager.default.removeItem(at: privateDir)
                showToast("Failed to create temporary Warp launcher script", isError: true)
                return
            }
            let body = "#!/bin/zsh\ntrap 'rm -f -- \"$0\"; rmdir -- \"$(dirname -- \"$0\")\" 2>/dev/null || true' EXIT\n\(command)\n"
            let bytes = Array(body.utf8)
            var written = 0
            while written < bytes.count {
                let n = bytes.withUnsafeBytes { raw in
                    Darwin.write(fd, raw.baseAddress!.advanced(by: written), bytes.count - written)
                }
                if n <= 0 {
                    Darwin.close(fd)
                    try? FileManager.default.removeItem(at: privateDir)
                    showToast("Failed to write Warp launcher script", isError: true)
                    return
                }
                written += n
            }
            Darwin.close(fd)
            Task.detached {
                let res = await ProcessRunner.run(executable: "/usr/bin/open", arguments: ["-a", "Warp", tmpScript.path])
                if res.exitCode != 0 {
                    try? FileManager.default.removeItem(at: privateDir)
                }
            }
        }

        showToast(toastLabel ?? "Opened in \(terminal.displayName)")
    }

    func openURL(_ url: URL) {
        NSWorkspace.shared.open(url)
    }

    func revealStoreInFinder() {
        NSWorkspace.shared.open(cowshHome)
    }

    func clearLogs() {
        logs.removeAll()
    }
}
