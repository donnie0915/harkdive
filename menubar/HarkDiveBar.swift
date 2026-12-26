import AppKit
import Foundation

struct DaemonStatus: Decodable {
    let running: Bool
    let pid: Int?
    let busy: Bool
    let active_task: String?
    let current_step: Int?
    let last_thought: String?
    let active_tokens: UInt64?
    let warm_codex_ready: Bool
    let warm_agy_ready: Bool?
    let socket: String?
}

final class HarkDiveBarApp: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private let menu = NSMenu()
    private let statusHeaderItem = NSMenuItem(title: "状态: 探测中…", action: nil, keyEquivalent: "")
    private let warmPoolItem = NSMenuItem(title: "后台引擎: 探测中…", action: nil, keyEquivalent: "")
    private let cancelItem = NSMenuItem(title: "立即停止当前任务", action: #selector(handleCancel), keyEquivalent: "x")
    private let showOverlayItem = NSMenuItem(title: "显示悬浮指令窗", action: #selector(handleShowOverlay), keyEquivalent: "h")
    private let tracesItem = NSMenuItem(title: "打开执行记录", action: #selector(handleOpenTraces), keyEquivalent: "")
    private let configItem = NSMenuItem(title: "打开配置文件", action: #selector(handleOpenConfig), keyEquivalent: ",")
    private let restartItem = NSMenuItem(title: "重启常驻热服务", action: #selector(handleRestart), keyEquivalent: "r")
    private let startItem = NSMenuItem(title: "启动常驻热服务", action: #selector(handleStart), keyEquivalent: "")
    private let stopItem = NSMenuItem(title: "停止常驻热服务", action: #selector(handleStop), keyEquivalent: "")
    private let logsItem = NSMenuItem(title: "打开守护日志", action: #selector(handleOpenLogs), keyEquivalent: "l")
    private let quitItem = NSMenuItem(title: "退出 HarkDiveBar", action: #selector(handleQuit), keyEquivalent: "q")

    private var timer: Timer?
    private var polling = false
    private let harkdiveBin: String

    override init() {
        self.harkdiveBin = HarkDiveBarApp.locateHarkDiveBinary()
        super.init()
    }

    private static func locateHarkDiveBinary() -> String {
        let envBin = ProcessInfo.processInfo.environment["HARKDIVE_BIN"]
        let homeBin = NSString(string: "~/.local/bin/harkdive").expandingTildeInPath
        let candidates: [String] = [
            envBin,
            homeBin,
            "/opt/homebrew/bin/harkdive",
            "/usr/local/bin/harkdive",
            Bundle.main.bundleURL
                .deletingLastPathComponent()
                .appendingPathComponent("HarkDive.app/Contents/MacOS/harkdive").path
        ].compactMap { $0 }

        for path in candidates where FileManager.default.isExecutableFile(atPath: path) {
            return path
        }
        return homeBin
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.menu = menu

        statusHeaderItem.isEnabled = false
        warmPoolItem.isEnabled = false
        cancelItem.target = self
        cancelItem.isEnabled = false
        showOverlayItem.target = self
        tracesItem.target = self
        configItem.target = self
        restartItem.target = self
        startItem.target = self
        stopItem.target = self
        logsItem.target = self
        quitItem.target = self

        menu.addItem(statusHeaderItem)
        menu.addItem(warmPoolItem)
        menu.addItem(cancelItem)
        menu.addItem(NSMenuItem.separator())
        menu.addItem(showOverlayItem)
        menu.addItem(tracesItem)
        menu.addItem(configItem)
        menu.addItem(NSMenuItem.separator())
        menu.addItem(restartItem)
        menu.addItem(startItem)
        menu.addItem(stopItem)
        menu.addItem(logsItem)
        menu.addItem(NSMenuItem.separator())
        menu.addItem(quitItem)

        applyStatus(nil)
        pollStatus()
        timer = Timer.scheduledTimer(withTimeInterval: 1.5, repeats: true) { [weak self] _ in
            self?.pollStatus()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        timer = nil
    }

    private func pollStatus() {
        if polling { return }
        polling = true
        let bin = harkdiveBin

        DispatchQueue.global(qos: .utility).async { [weak self] in
            let output = Self.runCommand(executable: bin, arguments: ["daemon", "status", "--json"])
            let decoded: DaemonStatus?
            if let data = output.data(using: .utf8) {
                decoded = try? JSONDecoder().decode(DaemonStatus.self, from: data)
            } else {
                decoded = nil
            }
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.polling = false
                self.applyStatus(decoded)
            }
        }
    }

    private static func formatCompactTokens(_ n: UInt64) -> String {
        if n < 1000 {
            return "\(n) tok"
        }
        return String(format: "%.1fk tok", Double(n) / 1000.0)
    }

    private func applyStatus(_ st: DaemonStatus?) {
        guard let button = statusItem.button else { return }

        guard let st = st, st.running else {
            button.image = NSImage(systemSymbolName: "bolt.slash.circle", accessibilityDescription: "HarkDive 离线")
            button.title = ""
            statusHeaderItem.title = "状态: 守护未启动"
            warmPoolItem.title = "后台引擎: 离线"
            cancelItem.isEnabled = false
            startItem.isEnabled = true
            stopItem.isEnabled = false
            restartItem.isEnabled = true
            return
        }

        if st.busy {
            button.image = NSImage(systemSymbolName: "bolt.circle.fill", accessibilityDescription: "HarkDive 运行中")
            let step = st.current_step ?? 0
            let tokens = st.active_tokens ?? 0
            let tokText = tokens > 0 ? Self.formatCompactTokens(tokens) : ""
            if step > 0 && !tokText.isEmpty {
                button.title = " 第\(step)步 · \(tokText)"
            } else if step > 0 {
                button.title = " 第\(step)步"
            } else {
                button.title = " 运行中"
            }
            let task = st.active_task?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "桌面任务"
            if step > 0 && !tokText.isEmpty {
                statusHeaderItem.title = "状态: 运行中 · 第 \(step) 步 · \(tokText) — \(task)"
            } else if step > 0 {
                statusHeaderItem.title = "状态: 运行中 · 第 \(step) 步 — \(task)"
            } else {
                statusHeaderItem.title = "状态: 运行中 — \(task)"
            }
            cancelItem.isEnabled = true
        } else {
            button.image = NSImage(systemSymbolName: "bolt.circle", accessibilityDescription: "HarkDive 就绪")
            button.title = ""
            statusHeaderItem.title = "状态: 就绪"
            cancelItem.isEnabled = false
        }

        let agyReady = st.warm_agy_ready ?? false
        let codexReady = st.warm_codex_ready
        warmPoolItem.title = "后台引擎: Gemini \(agyReady ? "就绪" : "启动中") · Codex \(codexReady ? "就绪" : "启动中")"
        startItem.isEnabled = false
        stopItem.isEnabled = true
        restartItem.isEnabled = true
    }

    private func runDaemonAction(_ args: [String]) {
        let bin = harkdiveBin
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            _ = Self.runCommand(executable: bin, arguments: args)
            DispatchQueue.main.async {
                self?.pollStatus()
            }
        }
    }

    private static func runCommand(executable: String, arguments: [String]) -> String {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments

        let stdoutPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = Pipe()

        do {
            try process.run()
            let data = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            return String(data: data, encoding: .utf8) ?? ""
        } catch {
            return ""
        }
    }

    @objc private func handleCancel() {
        runDaemonAction(["daemon", "cancel", "--json"])
    }

    @objc private func handleRestart() {
        runDaemonAction(["daemon", "restart"])
    }

    @objc private func handleStart() {
        runDaemonAction(["daemon", "start"])
    }

    @objc private func handleStop() {
        runDaemonAction(["daemon", "stop"])
    }

    @objc private func handleShowOverlay() {
        let siblingOverlay = Bundle.main.bundleURL
            .deletingLastPathComponent()
            .appendingPathComponent("HarkDiveOverlay.app").path
        let appCandidates = [
            siblingOverlay,
            "/Applications/HarkDiveOverlay.app"
        ]
        guard let target = appCandidates.first(where: { FileManager.default.fileExists(atPath: $0) }) else {
            return
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = [target]
        try? process.run()
    }

    @objc private func handleOpenTraces() {
        let tracesPath = NSString(string: "~/.cache/harkdive/traces").expandingTildeInPath
        try? FileManager.default.createDirectory(atPath: tracesPath, withIntermediateDirectories: true)
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = [tracesPath]
        try? process.run()
    }

    @objc private func handleOpenConfig() {
        let cfgPath = NSString(string: "~/.config/harkdive/config.toml").expandingTildeInPath
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = [cfgPath]
        try? process.run()
    }

    @objc private func handleOpenLogs() {
        let logPath = NSString(string: "~/Library/Logs/harkdive-daemon.stderr.log").expandingTildeInPath
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = [logPath]
        try? process.run()
    }

    @objc private func handleQuit() {
        NSApplication.shared.terminate(nil)
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let delegate = HarkDiveBarApp()
app.delegate = delegate
app.run()
