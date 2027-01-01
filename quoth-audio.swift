// quoth-audio — CoreAudio utilities for Quoth
// Usage: quoth-audio is-muted     → exit 0 if muted, 1 if not
//        quoth-audio unmute       → exit 0 on success, 1 on failure
//        quoth-audio play-queue   → gapless audio queue player (stdin/stdout)
//        quoth-audio play-queue --rust → command-driven Rust playback

import AVFoundation
import CoreAudio
import Foundation

// Ignore SIGUSR1 immediately so an early hotkey signal cannot terminate the
// process. play-queue installs its DispatchSource handler before starting the
// stdin reader. Rust uses ordered stdin commands instead of signals.
signal(SIGUSR1, SIG_IGN)

func getDefaultOutputDevice() -> AudioDeviceID? {
    var deviceID: AudioDeviceID = kAudioObjectUnknown
    var size = UInt32(MemoryLayout<AudioDeviceID>.size)
    var address = AudioObjectPropertyAddress(
        mSelector: kAudioHardwarePropertyDefaultOutputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain
    )
    guard AudioObjectHasProperty(AudioObjectID(kAudioObjectSystemObject), &address) else {
        return nil
    }
    let err = AudioObjectGetPropertyData(
        AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &deviceID
    )
    return (err == noErr && deviceID != kAudioObjectUnknown) ? deviceID : nil
}

func isMuted() -> Bool {
    guard let deviceID = getDefaultOutputDevice() else { return false }
    var muted: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    var address = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyMute,
        mScope: kAudioDevicePropertyScopeOutput,
        mElement: kAudioObjectPropertyElementMain
    )
    guard AudioObjectHasProperty(deviceID, &address) else { return false }
    let err = AudioObjectGetPropertyData(deviceID, &address, 0, nil, &size, &muted)
    return err == noErr && muted == 1
}

func unmute() -> Bool {
    guard let deviceID = getDefaultOutputDevice() else { return false }
    var muted: UInt32 = 0
    let size = UInt32(MemoryLayout<UInt32>.size)
    var address = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyMute,
        mScope: kAudioDevicePropertyScopeOutput,
        mElement: kAudioObjectPropertyElementMain
    )
    guard AudioObjectHasProperty(deviceID, &address) else { return false }
    let err = AudioObjectSetPropertyData(deviceID, &address, 0, nil, size, &muted)
    return err == noErr
}

// ── play-queue: gapless audio queue player ───────────────────────
// Reads tab-separated lines from stdin:
//   filepath\tepoch\toffset\tsent_len\tstatus_file\tpause_ms
// Outputs to stdout:
//   duration   (float, immediately after prepareToPlay)
//   DONE       (after playback finishes)
// With --rust, also reads START/PAUSE/RESUME, holds playback until START, adds
// READY and PLAYING, and exits at end of input. See src-tauri/src/tts/playback.rs.
// Writes STATUS_FILE with: epoch\nduration\noffset\nsent_len\n

private struct PlayItem {
    let player: AVAudioPlayer?  // nil when opening or preparation failed
    let duration: Double        // zero for an item that cannot be prepared
    let epoch: String
    let offset: String
    let sentLen: String
    let statusFile: String
    let pauseMs: Int
}

class QueuePlayer: NSObject, AVAudioPlayerDelegate {
    private var queue: [PlayItem] = []
    private var current: AVAudioPlayer?  // retain the playing instance
    private var currentItem: PlayItem?   // metadata for the playing instance
    private var playing = false
    private var paused = false            // toggled by SIGUSR1 (pause hotkey)
    private var stdinOpen = true
    private var manualStart = false       // Rust holds the first item until START
    private var started = false

    func useManualStart() {
        manualStart = true
    }

    func start() {
        DispatchQueue.global().async { [self] in
            while let line = readLine() {
                // Rust keeps stdin open and sends ordered commands. The manual
                // start gate prevents a short item from finishing before a
                // startup PAUSE command has been applied.
                if line == "START" || line == "PAUSE" || line == "RESUME" {
                    DispatchQueue.main.async { [self] in
                        switch line {
                        case "START":
                            self.started = true
                            if !self.playing { self.playNext() }
                        case "PAUSE":
                            self.setPaused(true)
                        case "RESUME":
                            self.setPaused(false)
                        default:
                            break
                        }
                    }
                    continue
                }
                let parts = line.split(separator: "\t", maxSplits: 5, omittingEmptySubsequences: false)
                guard parts.count >= 5 else { continue }
                let path = String(parts[0])
                let url = URL(fileURLWithPath: path)
                let pauseMs = parts.count >= 6 ? (Int(parts[5]) ?? 0) : 0
                var player: AVAudioPlayer?
                var duration = 0.0
                do {
                    let p = try AVAudioPlayer(contentsOf: url)
                    p.delegate = self
                    if p.prepareToPlay() && p.duration > 0 {
                        player = p
                        duration = p.duration
                    } else {
                        p.delegate = nil
                        fputs("ERROR: cannot prepare \(path)\n", stderr)
                    }
                } catch {
                    fputs("ERROR: cannot open \(path)\n", stderr)
                }
                // Keep failed items in the queue so their DONE lines cannot jump
                // ahead of earlier valid items.
                let item = PlayItem(
                    player: player,
                    duration: duration,
                    epoch: String(parts[1]),
                    offset: String(parts[2]),
                    sentLen: String(parts[3]),
                    statusFile: String(parts[4]),
                    pauseMs: pauseMs
                )
                DispatchQueue.main.async { [self] in
                    // Rust waits for READY before sending START. The item is
                    // queued before that command can start playback.
                    if manualStart {
                        print("READY")
                        fflush(stdout)
                    }
                    // Print duration immediately so bash can generate the next sentence.
                    // Failed items use 0.000 but still unblock the reader.
                    print(String(format: "%.3f", item.duration))
                    fflush(stdout)
                    self.queue.append(item)
                    if !self.playing { self.playNext() }
                }
            }
            DispatchQueue.main.async { [self] in
                // The app keeps stdin open until it is finished with this
                // helper. End of input means it stopped, quit, or crashed, so
                // never play on (or wait forever while paused) without it.
                if manualStart { exit(0) }
                self.stdinOpen = false
                if !self.playing { CFRunLoopStop(CFRunLoopGetMain()) }
            }
        }
    }

    private func playNext() {
        guard !manualStart || started else { return }
        while true {
            guard !queue.isEmpty else {
                current = nil
                currentItem = nil
                playing = false
                if !stdinOpen { CFRunLoopStop(CFRunLoopGetMain()) }
                return
            }
            playing = true
            let item = queue.removeFirst()
            current = item.player  // retain while playing (delegate is weak)
            currentItem = item     // metadata for pause/resume status rewrites

            guard let player = item.player else {
                // An item that could not be prepared still gets its DONE line.
                // Continue in this loop to preserve the input queue order.
                writeStatus(item, pausedTime: -1)
                printDone()
                continue
            }

            let startPlaying = { [self] in
                // Hold silently if paused so the sentence begins exactly on resume.
                writeStatus(item, pausedTime: paused ? 0 : -1)
                if paused { return }
                beginOrFinish(player)
            }

            let delay = Double(item.pauseMs) / 1000.0
            if manualStart {
                // Let already queued PAUSE/RESUME commands run before the
                // first audio callback. This closes the short-audio START race.
                DispatchQueue.main.async(execute: startPlaying)
            } else if delay > 0 {
                DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: startPlaying)
            } else {
                startPlaying()
            }
            return
        }
    }

    /// Start or continue the current item. Rust treats PLAYING as proof that
    /// audio was heard, so only report it once the player has really started.
    private func beginOrFinish(_ player: AVAudioPlayer) {
        guard player.isPlaying || player.play() else {
            finishCurrent(player: player)
            return
        }
        if manualStart {
            print("PLAYING")
            fflush(stdout)
        }
    }

    private func printDone() {
        print("DONE")
        fflush(stdout)
    }

    private func finishCurrent(player: AVAudioPlayer) {
        // A failed play() can be followed by a late delegate callback.  Only
        // complete the item that is actually current.
        guard let item = currentItem, let currentPlayer = item.player, currentPlayer === player else {
            return
        }
        printDone()
        playNext()
    }

    func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        finishCurrent(player: player)
    }

    // ── Pause / resume ───────────────────────────────────────────────
    // Toggled by SIGUSR1 from the menu-bar app.  Uses AVAudioPlayer.pause()
    // (glitch-free, keeps position) rather than freezing the process.  Writes a
    // 5th STATUS_FILE line: the paused position in seconds while paused, or -1
    // while playing.  On resume the start epoch is rewritten to (now − position)
    // so the app's wall-clock progress estimate stays accurate afterwards.
    func setPaused(_ newValue: Bool) {
        guard paused != newValue else { return }
        paused = newValue
        guard let item = currentItem, let player = item.player else { return }  // nothing loaded yet
        if paused {
            player.pause()
            writeStatus(item, pausedTime: player.currentTime)
        } else {
            let virtualStart = Date().timeIntervalSince1970 - player.currentTime
            writeStatus(item, pausedTime: -1, epochOverride: virtualStart)
            beginOrFinish(player)
        }
    }

    func togglePause() {
        setPaused(!paused)
    }

    private func writeStatus(_ item: PlayItem, pausedTime: Double, epochOverride: Double? = nil) {
        let epoch = epochOverride.map { String(format: "%.3f", $0) } ?? item.epoch
        let status = "\(epoch)\n"
            + "\(String(format: "%.3f", item.duration))\n"
            + "\(item.offset)\n\(item.sentLen)\n"
            + "\(String(format: "%.3f", pausedTime))\n"
        try? status.write(toFile: item.statusFile, atomically: true, encoding: .utf8)
    }
}

func runPlayQueue() -> Never {
    signal(SIGTERM) { _ in exit(0) }
    signal(SIGINT) { _ in exit(0) }
    let qp = QueuePlayer()

    // SIGUSR1 remains the legacy toggle used by the Swift app. Rust uses the
    // ordered START/PAUSE/RESUME commands on stdin instead.
    let pauseSignal = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
    pauseSignal.setEventHandler { qp.togglePause() }
    pauseSignal.resume()
    if CommandLine.arguments.contains("--rust") {
        qp.useManualStart()
    }
    qp.start()

    CFRunLoopRun()
    _ = pauseSignal  // keep the source alive for the run loop's lifetime
    exit(0)
}

// ── Main ─────────────────────────────────────────────────────────

guard CommandLine.arguments.count >= 2 else {
    fputs("Usage: quoth-audio <is-muted|unmute|play-queue>\n", stderr)
    exit(2)
}

switch CommandLine.arguments[1] {
case "is-muted":
    exit(isMuted() ? 0 : 1)
case "unmute":
    exit(unmute() ? 0 : 1)
case "play-queue":
    runPlayQueue()
default:
    fputs("Unknown command: \(CommandLine.arguments[1])\n", stderr)
    exit(2)
}
