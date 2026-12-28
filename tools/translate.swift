// One bounded, NUL-separated batch on stdin. No URL, profile, command-line
// text, pack download or UI. Exit codes are interpreted by the window.
import Darwin
import Foundation
import NaturalLanguage
import Translation

@main
struct Translate {
    static func main() async {
        alarm(45)
        guard #available(macOS 26, *) else { exit(10) }
        let input = FileHandle.standardInput
        var data = Data()
        while data.count <= 65536 {
            let piece = input.readData(ofLength: 8192)
            if piece.isEmpty { break }
            data.append(piece)
        }
        guard data.count <= 65536, let text = String(data: data, encoding: .utf8) else { exit(11) }
        let fields = text.components(separatedBy: "\0")
        guard (3...66).contains(fields.count) else { exit(11) }
        let words = fields.dropFirst(2)
        let language: String
        if fields[0].isEmpty {
            guard let detected = NLLanguageRecognizer.dominantLanguage(for: words.joined(separator: " ")),
                  detected != .undetermined else { exit(12) }
            language = detected.rawValue
        } else {
            language = fields[0]
        }
        guard !fields[1].isEmpty else {
            FileHandle.standardOutput.write(Data(language.utf8))
            return
        }
        let source = Locale.Language(identifier: language)
        let target = Locale.Language(identifier: fields[1])
        switch await LanguageAvailability().status(from: source, to: target) {
        case .installed: break
        case .supported: exit(13)
        default: exit(14)
        }
        do {
            let session = TranslationSession(installedSource: source, target: target)
            let requests = words.map { TranslationSession.Request(sourceText: $0) }
            let answers = try await session.translations(from: requests)
            let out = answers.map(\.targetText)
            guard out.count == words.count, out.allSatisfy({ !$0.contains("\0") && $0.utf8.count <= 32768 }) else { exit(11) }
            FileHandle.standardOutput.write(Data(out.joined(separator: "\0").utf8))
        } catch {
            exit(15)
        }
    }
}
