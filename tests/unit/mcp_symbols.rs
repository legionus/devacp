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
