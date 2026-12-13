import ChatCore
import Foundation
import LatchMobileKit

/// The JSON Schema of an agent's form, for the flat subset that can be drawn
/// as fields. Anything else is not parsed at all: submitting part of a form
/// would answer a question the person never saw.
struct ChatFormSchema {
    private struct Field {
        let display: ChatFormField
        /// The wire value behind each of `display.options`, by position.
        let choices: [ConversationJSONValue]
    }

    private static let maximumFields = 32
    private static let maximumChoices = 32
    private static let maximumSubmissionBytes = 16 * 1024

    private let fields: [Field]

    var chatForm: ChatForm { ChatForm(fields: fields.map(\.display)) }

    init?(_ schema: [String: ConversationJSONValue]?) {
        guard let schema, schema["type"]?.string == "object",
              Set(schema.keys).isSubset(of: [
                  "$schema", "type", "properties", "required", "additionalProperties", "title", "description",
              ]),
              let properties = schema["properties"]?.object, properties.count <= Self.maximumFields else { return nil }
        let required = Set((schema["required"]?.array ?? []).compactMap(\.string))
        guard required.isSubset(of: Set(properties.keys)) else { return nil }
        var fields: [Field] = []
        for (id, property) in properties.sorted(by: { $0.key < $1.key }) {
            guard !id.isEmpty, id.utf8.count <= 256,
                  let field = Self.field(id, property.object, isRequired: required.contains(id)) else { return nil }
            fields.append(field)
        }
        self.fields = fields
    }

    /// The values as the Hub takes them, or nil when one does not belong to
    /// its field, a required one is missing, or the whole is too large.
    func submission(_ values: [String: ChatFormValue]) -> [String: ConversationJSONValue]? {
        guard Set(values.keys).isSubset(of: Set(fields.map(\.display.id))) else { return nil }
        var form: [String: ConversationJSONValue] = [:]
        for field in fields {
            guard let value = values[field.display.id] else {
                if field.display.isRequired { return nil }
                continue
            }
            guard let accepted = field.display.accepted(value) else { return nil }
            switch accepted {
            case .text(let text): form[field.display.id] = .string(text)
            case .boolean(let value): form[field.display.id] = .boolean(value)
            case .integer(let value): form[field.display.id] = .integer(value)
            case .number(let value): form[field.display.id] = .number(value)
            case .option(let id):
                guard let index = Int(id), field.choices.indices.contains(index) else { return nil }
                form[field.display.id] = field.choices[index]
            }
        }
        guard let data = try? JSONEncoder().encode(form), data.count <= Self.maximumSubmissionBytes else { return nil }
        return form
    }

    private static func field(_ id: String, _ schema: [String: ConversationJSONValue]?, isRequired: Bool) -> Field? {
        guard let schema,
              Set(schema.keys).isSubset(of: [
                  "type", "title", "description", "enum", "default", "minLength", "maxLength", "minimum", "maximum",
              ]),
              let type = schema["type"]?.string else { return nil }
        let kind: ChatFormField.Kind
        switch type {
        case "string": kind = .text
        case "boolean": kind = .boolean
        case "integer": kind = .integer
        case "number": kind = .number
        default: return nil
        }

        var display = ChatFormField(
            id: id,
            label: schema["title"]?.string ?? id,
            help: schema["description"]?.string,
            kind: kind,
            isRequired: isRequired,
            defaultValue: schema["default"]?.formValue,
            minimumLength: schema["minLength"]?.formInteger,
            maximumLength: schema["maxLength"]?.formInteger,
            maximumBytes: kind == .text ? ChatRequestMapping.maximumTextBytes : nil,
            minimum: schema["minimum"]?.formNumber,
            maximum: schema["maximum"]?.formNumber
        )
        guard let choices = schema["enum"]?.array else { return Field(display: display, choices: []) }
        // Each choice must be a value the field itself would take.
        guard !choices.isEmpty, choices.count <= maximumChoices, choices.allSatisfy({ choice in
            !choice.formLabel.isEmpty && choice.formValue.map { display.accepted($0) == $0 } == true
        }) else { return nil }
        display.kind = .choice
        display.options = choices.enumerated().map { ChatFormField.Option(id: String($0), label: $1.formLabel) }
        display.defaultValue = schema["default"].flatMap(choices.firstIndex(of:)).map { .option(id: String($0)) }
        return Field(display: display, choices: choices)
    }
}

private extension ConversationJSONValue {
    var formValue: ChatFormValue? {
        switch self {
        case .string(let value): .text(value)
        case .boolean(let value): .boolean(value)
        case .integer(let value): .integer(value)
        case .number(let value): .number(value)
        case .null, .array, .object: nil
        }
    }

    var formInteger: Int? {
        if case .integer(let value) = self { return Int(clamping: value) }
        return nil
    }

    var formNumber: Double? {
        switch self {
        case .integer(let value): Double(value)
        case .number(let value): value
        default: nil
        }
    }

    var formLabel: String {
        switch self {
        case .string(let value): value
        case .boolean(let value): value ? "Yes" : "No"
        case .integer(let value): String(value)
        case .number(let value): String(value)
        default: ""
        }
    }
}
