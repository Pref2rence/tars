use super::{Language, keyword_style, number_style, type_style};
use crate::theme::Theme;
use ratatui::style::Style;

pub(super) fn classify_word(lang: Language, word: &str, theme: &Theme) -> Option<Style> {
    if is_literal_word(lang, word) {
        return Some(number_style(theme));
    }
    if is_keyword(lang, word) {
        return Some(keyword_style(theme));
    }
    if is_builtin_type(lang, word) {
        return Some(type_style(theme));
    }
    if lang != Language::Sql && word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        return Some(type_style(theme));
    }
    None
}

fn is_literal_word(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust | Language::Shell | Language::Toml => matches!(word, "true" | "false"),
        Language::TypeScript => {
            matches!(
                word,
                "true" | "false" | "null" | "undefined" | "NaN" | "Infinity"
            )
        }
        Language::Python => matches!(word, "True" | "False" | "None"),
        Language::Go => matches!(word, "true" | "false" | "nil" | "iota"),
        Language::Json => matches!(word, "true" | "false" | "null"),
        Language::Yaml => matches!(word, "true" | "false" | "null" | "True" | "False" | "Null"),
        Language::Sql => {
            word.eq_ignore_ascii_case("true")
                || word.eq_ignore_ascii_case("false")
                || word.eq_ignore_ascii_case("null")
        }
        Language::CFamily => matches!(word, "true" | "false" | "NULL" | "nullptr"),
        Language::Diff => false,
    }
}

fn is_keyword(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => RUST_KEYWORDS.contains(&word),
        Language::TypeScript => TS_KEYWORDS.contains(&word),
        Language::Python => PYTHON_KEYWORDS.contains(&word),
        Language::Go => GO_KEYWORDS.contains(&word),
        Language::Shell => SHELL_KEYWORDS.contains(&word),
        Language::CFamily => C_KEYWORDS.contains(&word),
        Language::Sql => SQL_KEYWORDS.iter().any(|kw| word.eq_ignore_ascii_case(kw)),
        Language::Json | Language::Toml | Language::Yaml | Language::Diff => false,
    }
}

fn is_builtin_type(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => matches!(
            word,
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "str"
        ),
        Language::TypeScript => matches!(
            word,
            "string"
                | "number"
                | "boolean"
                | "any"
                | "unknown"
                | "never"
                | "object"
                | "symbol"
                | "bigint"
        ),
        Language::Python => matches!(
            word,
            "int"
                | "str"
                | "float"
                | "bool"
                | "list"
                | "dict"
                | "set"
                | "tuple"
                | "bytes"
                | "object"
        ),
        Language::Go => matches!(
            word,
            "bool"
                | "byte"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
        ),
        Language::CFamily => matches!(
            word,
            "size_t"
                | "ssize_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "std"
                | "string"
                | "vector"
        ),
        Language::Sql => SQL_TYPES.iter().any(|ty| word.eq_ignore_ascii_case(ty)),
        Language::Shell | Language::Json | Language::Toml | Language::Yaml | Language::Diff => {
            false
        }
    }
}

const RUST_KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "static",
    "struct",
    "super",
    "trait",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "yield",
    "try",
    "macro_rules",
];

const TS_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "namespace",
    "new",
    "of",
    "package",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "type",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "match", "case", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
    "yield",
];

const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];

const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "time", "coproc", "local", "export", "readonly", "declare",
    "typeset", "unset", "return", "exit", "break", "continue", "source", "eval", "exec", "set",
    "shift",
];

const C_KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "and",
    "asm",
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "char8_t",
    "char16_t",
    "char32_t",
    "class",
    "co_await",
    "co_return",
    "co_yield",
    "concept",
    "const",
    "consteval",
    "constexpr",
    "constinit",
    "const_cast",
    "continue",
    "decltype",
    "default",
    "delete",
    "do",
    "double",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "operator",
    "or",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "thread_local",
    "throw",
    "try",
    "typedef",
    "typeid",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "wchar_t",
    "while",
];

const SQL_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "CREATE",
    "ALTER",
    "DROP",
    "TABLE",
    "INDEX",
    "VIEW",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "ON",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "EXISTS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "GROUP",
    "BY",
    "HAVING",
    "ORDER",
    "ASC",
    "DESC",
    "LIMIT",
    "OFFSET",
    "UNION",
    "ALL",
    "DISTINCT",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "UNIQUE",
    "CHECK",
    "DEFAULT",
    "CONSTRAINT",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "TRANSACTION",
    "WITH",
    "RECURSIVE",
    "RETURNING",
    "EXPLAIN",
    "ANALYZE",
    "PRAGMA",
    "VACUUM",
    "IF",
];

const SQL_TYPES: &[&str] = &[
    "INT",
    "INTEGER",
    "BIGINT",
    "SMALLINT",
    "TEXT",
    "VARCHAR",
    "CHAR",
    "BOOLEAN",
    "BOOL",
    "REAL",
    "FLOAT",
    "DOUBLE",
    "DECIMAL",
    "NUMERIC",
    "BLOB",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "JSON",
    "JSONB",
    "UUID",
];
