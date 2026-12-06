import Foundation

/// `tests/swift_lsp.rs` が型シグネチャを比べる関数。本体の違いは型シグネチャに効かない。
func doubled(value: Int) -> Int {
    value * 2
}

func tripled(value: Int) -> Int {
    value * 3
}

func scaled(by value: Int) -> Int {
    value * 2
}

func halved(value: Double) -> Int {
    Int(value / 2)
}

func unwrapped(value: Int?) -> Int {
    value ?? 0
}

func defaulted(value: Optional<Int>) -> Int {
    value ?? 1
}

/// 制約付きの extension のメンバー。hover は `where` を綴らない（sourcekit-lsp 6.4.2）。
extension Array where Element == Int {
    func summed(by scale: Int) -> Int {
        reduce(0, +) * scale
    }
}

extension Array where Element == Int {
    func totalled(by factor: Int) -> Int {
        reduce(0, +) * factor
    }
}

extension Array where Element == Double {
    func weighted(by scale: Int) -> Int {
        Int(reduce(0, +)) * scale
    }
}

extension Array where Element == [Int] {
    func flattened(by scale: Int) -> Int {
        joined().reduce(0, +) * scale
    }
}

extension Array<Int> {
    func counted(by scale: Int) -> Int {
        count * scale
    }
}

extension Array<Double> {
    func measured(by scale: Int) -> Int {
        count * scale
    }
}

extension [Int] {
    func sugared(by scale: Int) -> Int {
        count * scale
    }
}

/// `Money.swift` の `typealias` を通る関数。
func charged(value: Money) -> Int {
    value * 2
}

func costed(value: Cost) -> Int {
    Int(value / 2)
}

func feed(value: Fee) -> Int {
    value * 2
}

func coupled(value: Couple<Int>) -> Int {
    value.0
}

func paired(value: (Int, Int)) -> Int {
    value.0
}

func mixed(value: (Int, Double)) -> Int {
    value.0
}

func boxed(value: Box<Int>.Item) -> Int {
    value * 2
}

/// 標準ライブラリ・Foundation の生成インタフェースにある `typealias` を通る関数。
func waited(value: TimeInterval) -> Int {
    Int(value / 2)
}

func coded(value: Codable) -> Int {
    0
}

func composed(value: Decodable & Encodable) -> Int {
    0
}

func objected(value: AnyObject) -> Int {
    0
}

func existentialObject(value: any AnyObject) -> Int {
    0
}

func described(value: CustomStringConvertible) -> Int {
    0
}

func existentialDescribed(value: any CustomStringConvertible) -> Int {
    0
}

func sendableObject(value: AnyObject & Sendable) -> Int {
    0
}

func existentialSendableObject(value: any AnyObject & Sendable) -> Int {
    0
}

func qualifiedObject(value: Swift.AnyObject) -> Int {
    0
}

func qualifiedInt(value: Swift.Int) -> Int {
    0
}

typealias SharedObject = AnyObject

func sharedObject(value: SharedObject) -> Int {
    0
}

/// 標準ライブラリと同じ名前を宣言し直した型。`Int` を指す。
enum LocalObjects {
    typealias AnyObject = Int
}

func localObject(value: LocalObjects.AnyObject) -> Int {
    0
}

func ranged(value: NSRange) -> Int {
    0
}

func quickLooked(value: PlaygroundQuickLook) -> Int {
    0
}

typealias IntMetatype = Int.Type

func aliasedMetatype(value: IntMetatype) -> Int {
    0
}

func writtenMetatype(value: Int.Type) -> Int {
    0
}

func classMetatype(value: AnyClass) -> Int {
    0
}

func objectMetatype(value: AnyObject.Type) -> Int {
    0
}

func objectProtocolMetatype(value: (any AnyObject).Type) -> Int {
    0
}

protocol MetatypeProtocol {}

func legacyNestedMetatype(value: MetatypeProtocol.Type.Type) -> Int {
    0
}

func explicitNestedMetatype(value: (any MetatypeProtocol.Type).Type) -> Int {
    0
}

func firstProcess(on date: Date, value: Process) {
    _ = value.isRunning
}

func dated(on date: Date) -> Int {
    0
}

/// `Date` の宣言は FoundationEssentials の生成インタフェースにあり、`Foundation` は再輸出したモジュール。
func qualifiedDate(on date: Foundation.Date) -> Int {
    0
}

struct Ledger {
    struct Entry {}
}

func ledgered(value: Ledger) -> Int {
    0
}

func qualifiedLedger(value: Shop.Ledger) -> Int {
    0
}

func qualifiedEntry(value: Shop.Ledger.Entry) -> Int {
    0
}

func entried(value: Ledger.Entry) -> Int {
    0
}
