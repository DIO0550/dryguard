import Foundation

typealias WorkerProcess = Process

func secondProcess(on date: Date, value: Process) {
    _ = value.processIdentifier
}

func aliasedProcess(on date: Date, value: WorkerProcess) {
    _ = value.isRunning
}

func processPipe(on date: Date, value: Pipe) {
    _ = value.fileHandleForReading
}

func retained(value: AnyObject) -> Int {
    0
}
