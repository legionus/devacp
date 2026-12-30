// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn extracts_rust_symbols_with_impl_children() {
    let src = r#"
pub struct Config {
    pub port: u16,
}

impl Config {
    pub fn new(port: u16) -> Self {
        Self { port }
    }
}

pub fn run() {}
"#;
    let syms = extract_file_symbols(Path::new("src/config.rs"), src);
    assert_eq!(syms.len(), 3);
    assert_eq!(syms[0].name, "Config");
    assert_eq!(syms[0].kind, "struct");
    assert_eq!(syms[1].kind, "impl");
    assert_eq!(syms[1].children.len(), 1);
    assert_eq!(syms[1].children[0].name, "new");
    assert_eq!(syms[2].name, "run");

    let found = find_symbol_in_file(Path::new("src/config.rs"), src, "Config::new").unwrap();
    assert_eq!(found.name, "new");
    assert_eq!(found.start_line, 7);
}

#[test]
fn extracts_python_and_go_and_ts_and_c_symbols() {
    let py = "class App:\n    def start(self):\n        pass\n\ndef helper():\n    return 1\n";
    let py_syms = extract_file_symbols(Path::new("app.py"), py);
    assert_eq!(py_syms.len(), 2);
    assert_eq!(py_syms[0].name, "App");
    assert_eq!(py_syms[0].children[0].name, "start");
    assert_eq!(py_syms[1].name, "helper");

    let go = "package main\ntype Server struct{}\nfunc (s *Server) Serve() {}\nfunc main() {}\n";
    let go_syms = extract_file_symbols(Path::new("main.go"), go);
    assert_eq!(go_syms.len(), 3);
    assert_eq!(go_syms[0].name, "Server");
    assert_eq!(go_syms[1].kind, "method");
    assert_eq!(go_syms[2].name, "main");

    let ts = "export interface User { id: string }\nexport class Store { get() {} }\nexport const fetchUser = () => {};\n";
    let ts_syms = extract_file_symbols(Path::new("store.ts"), ts);
    assert_eq!(ts_syms.len(), 3);
    assert_eq!(ts_syms[0].name, "User");
    assert_eq!(ts_syms[1].name, "Store");
    assert_eq!(ts_syms[1].children[0].name, "get");
    assert_eq!(ts_syms[2].name, "fetchUser");

    let c = "struct Point { int x; };\nint add(int a, int b) { return a + b; }\n";
    let c_syms = extract_file_symbols(Path::new("math.c"), c);
    assert_eq!(c_syms.len(), 2);
    assert_eq!(c_syms[0].name, "Point");
    assert_eq!(c_syms[1].name, "add");
}

#[test]
fn extracts_markdown_headings_ignoring_code_blocks() {
    let md = "# Title\n```bash\n# comment\n```\n## Section\n";
    let syms = extract_file_symbols(Path::new("README.md"), md);
    assert_eq!(syms.len(), 2);
    assert_eq!(syms[0].name, "Title");
    assert_eq!(syms[1].name, "Section");
}

#[test]
fn extracts_c_header_symbols_rust_macros_and_multiline_signatures() {
    let hdr = r#"
#define MAX_ITEMS 64
#define CLAMP(x, lo, hi) \
    ((x) < (lo) ? (lo) : ((x) > (hi) ? (hi) : (x)))
union Value {
    int i;
    double d;
};
typedef struct Node {
    int id;
} Node;
extern int process_items(
    const Node *items,
    int count
);
"#;
    let syms = extract_file_symbols(Path::new("include/api.h"), hdr);
    let pairs: Vec<(&str, &str)> = syms
        .iter()
        .map(|s| (s.kind.as_str(), s.name.as_str()))
        .collect();
    assert!(pairs.contains(&("macro", "MAX_ITEMS")), "got: {pairs:?}");
    assert!(pairs.contains(&("macro", "CLAMP")), "got: {pairs:?}");
    assert!(pairs.contains(&("union", "Value")), "got: {pairs:?}");
    assert!(pairs.contains(&("typedef", "Node")), "got: {pairs:?}");
    assert!(pairs.contains(&("decl", "process_items")), "got: {pairs:?}");
    let decl = syms.iter().find(|s| s.name == "process_items").unwrap();
    assert!(
        decl.signature.contains("const Node *items, int count"),
        "expected collapsed signature, got: {}",
        decl.signature
    );

    let rs = r#"
macro_rules! my_vec {
    ($($x:expr),*) => { vec![$($x),*] };
}
pub fn compute(
    alpha: usize,
    beta: &str,
) -> Option<usize> {
    Some(alpha + beta.len())
}
"#;
    let rs_syms = extract_file_symbols(Path::new("src/lib.rs"), rs);
    assert!(
        rs_syms
            .iter()
            .any(|s| s.kind == "macro" && s.name == "my_vec")
    );
    let func = rs_syms.iter().find(|s| s.name == "compute").unwrap();
    assert!(
        func.signature
            .contains("alpha: usize, beta: &str, ) -> Option<usize>"),
        "got: {}",
        func.signature
    );
}

#[test]
fn extracts_symbols_across_remaining_languages_and_regex_fallbacks() {
    // Rust: enum, trait, trait impl, mod, type, const, static, fn signature.
    let rs = r#"
pub enum State { Idle, Running }
pub trait Worker {
    fn work(&self);
}
impl Worker for State {
    fn work(&self) {}
}
pub mod inner {
    pub type Id = u64;
    pub const LIMIT: usize = 10;
    pub static FLAG: bool = true;
}
"#;
    assert!(is_supported_symbol_file(Path::new("a.rs")));
    assert!(!is_supported_symbol_file(Path::new("a.unknown")));
    assert!(extract_file_symbols(Path::new("a.unknown"), "fn x() {}").is_empty());
    assert!(find_symbols_in_file(Path::new("a.rs"), rs, "  ").is_empty());
    let rs_syms = extract_file_symbols(Path::new("a.rs"), rs);
    for (k, n) in [
        ("enum", "State"),
        ("trait", "Worker"),
        ("impl", "Worker for State"),
        ("mod", "inner"),
    ] {
        assert!(
            rs_syms.iter().any(|s| s.kind == k && s.name == n),
            "missing {k} {n}: {rs_syms:?}"
        );
    }
    assert!(find_symbol_in_file(Path::new("a.rs"), rs, "LIMIT").is_some());
    assert!(find_symbol_in_file(Path::new("a.rs"), rs, "worker.work").is_some());
    assert!(find_symbol_in_file(Path::new("a.rs"), rs, "inner::id").is_some());

    // Python decorated async def.
    let py = "@cache\nasync def fetch():\n    return 1\n";
    let py_syms = extract_file_symbols(Path::new("a.py"), py);
    assert_eq!(py_syms[0].name, "fetch");
    assert_eq!(py_syms[0].start_line, 1);

    // Go interface & custom type.
    let go = "package p\ntype Reader interface { Read() }\ntype Alias int\n";
    let go_syms = extract_file_symbols(Path::new("a.go"), go);
    assert!(
        go_syms
            .iter()
            .any(|s| s.kind == "interface" && s.name == "Reader")
    );
    assert!(
        go_syms
            .iter()
            .any(|s| s.kind == "type" && s.name == "Alias")
    );

    // TypeScript / TSX: type alias, enum, function, generator.
    let tsx = "export type ID = string;\nexport enum Kind { A }\nfunction render() { return <div/>; }\nfunction* gen() { yield 1; }\n";
    let tsx_syms = extract_file_symbols(Path::new("c.tsx"), tsx);
    for n in ["ID", "Kind", "render", "gen"] {
        assert!(
            tsx_syms.iter().any(|s| s.name == n),
            "missing {n}: {tsx_syms:?}"
        );
    }

    // C++ namespace, class, enum, method declaration, pointer decl.
    let cpp = r#"
namespace core {
enum Mode { Fast };
class Engine {
    void start();
};
int *make_ptr(int x);
}
"#;
    let cpp_syms = extract_file_symbols(Path::new("a.cpp"), cpp);
    assert!(
        cpp_syms
            .iter()
            .any(|s| s.kind == "namespace" && s.name == "core")
    );
    let ns_children = &cpp_syms[0].children;
    assert!(
        ns_children
            .iter()
            .any(|s| s.kind == "enum" && s.name == "Mode")
    );
    assert!(
        ns_children
            .iter()
            .any(|s| s.kind == "class" && s.name == "Engine")
    );
    assert!(
        ns_children
            .iter()
            .any(|s| s.kind == "decl" && s.name == "make_ptr")
    );

    // Regex fallbacks: TOML, YAML, Shell, Java/Kotlin, Ruby.
    let toml_syms = extract_file_symbols(
        Path::new("Cargo.toml"),
        "[package]\nname = \"x\"\n[[bin]]\n",
    );
    assert_eq!(toml_syms.len(), 2);
    let yaml_syms = extract_file_symbols(Path::new("ci.yml"), "name: CI\njobs:\n  test: {}\n");
    assert_eq!(yaml_syms.len(), 2);
    let sh_syms = extract_file_symbols(
        Path::new("run.sh"),
        "function setup() {\n  :\n}\ncleanup() {\n  :\n}\n",
    );
    assert_eq!(sh_syms.len(), 2);
    let kt_syms = extract_file_symbols(
        Path::new("Main.kt"),
        "public class App {}\nprivate fun start() {}\n",
    );
    assert_eq!(kt_syms.len(), 2);
    let rb_syms = extract_file_symbols(
        Path::new("app.rb"),
        "module Core\n  class Bot\n    def run!\n    end\n  end\nend\n",
    );
    assert_eq!(rb_syms.len(), 3);
}

#[test]
fn find_symbols_matches_deep_dot_qualified_names() {
    let cpp = r#"
namespace outer {
class Engine {
    void start() {}
};
}
"#;
    let exact = find_symbols_in_file(Path::new("deep.cpp"), cpp, "outer.Engine.start");
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].0, "outer::Engine::start");

    let partial = find_symbols_in_file(Path::new("deep.cpp"), cpp, "Engine.start");
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].0, "outer::Engine::start");
}

#[test]
fn python_signature_stops_at_header_colon_and_extracted_lookup_matches() {
    let py = r#"
def compute(
    x: dict[str, int],
    y: str = "a:b",
) -> bool:
    payload = {"inner": 1}
    return len(payload) > 0
"#;
    let syms = extract_file_symbols(Path::new("calc.py"), py);
    assert_eq!(syms.len(), 1);
    assert_eq!(
        syms[0].signature,
        r#"def compute( x: dict[str, int], y: str = "a:b", ) -> bool"#
    );

    let exact = find_symbols_in_extracted(&syms, "compute");
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].0, "compute");

    let fuzzy = find_symbols_in_extracted(&syms, "COMP");
    assert_eq!(fuzzy.len(), 1);
    assert_eq!(fuzzy[0].1.name, "compute");
}
