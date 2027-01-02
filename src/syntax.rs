//! Syntax-only leads. Names are intentionally unqualified and may refer to
//! different symbols in different scopes.
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::Path;
use tree_sitter::{Language, Node, ParseOptions, Parser, TreeCursor};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Facts {
    pub definitions: Vec<Definition>,
    /// Named public aliases, shared by declarations of the same module binding.
    aliases: BTreeMap<String, Vec<String>>,
    pub references: Vec<Reference>,
    pub members: Vec<Member>,
    /// Line spans of returned objects, including multiline property lists.
    pub returned_objects: Vec<(u32, u32)>,
}

/// A plain receiver and one member, excluding computed and chained receivers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub receiver: String,
    pub name: String,
    pub line: u32,
    pub call: bool,
}

fn member(node: Node<'_>, source: &str, role: Role) -> Option<Member> {
    let field = match node.kind() {
        "attribute" => "attribute",
        "member_expression" if role != Role::CallableTarget => "property",
        _ => return None,
    };
    let object = node.child_by_field_name("object")?;
    let receiver = match object.kind() {
        "identifier" => identifier(object, source)?,
        "this" => "this",
        _ => return None,
    };
    let name = identifier(node.child_by_field_name(field)?, source)?;
    Some(Member {
        receiver: receiver.to_owned(),
        name: name.to_owned(),
        line: node.start_position().row as u32 + 1,
        call: role == Role::Call,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Definition {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub callable: bool,
    pub nested: bool,
    pub test_only: bool,
    /// True when the starting source line fits inside the trace source reader's per-line limit.
    pub line_verifiable: bool,
    /// Enclosing scopes for comparing this file with its base revision.
    pub owner_hash: u64,
    /// Structural owner without control-flow branches, for deduplicating aliases.
    pub binding_owner_hash: u64,
    exported: bool,
    pub body_hash: u64,
}

fn line_verifiable(source: &str, start_byte: usize) -> bool {
    let line_start = source[..start_byte].rfind('\n').map_or(0, |i| i + 1);
    let rest = &source[line_start..];
    let line_len = rest.find('\n').map_or(rest.len(), |i| i + 1);
    line_len <= 128 * 1024
}

fn collect_pattern_names<'a>(node: Node<'a>, source: &'a str, out: &mut Vec<&'a str>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if let Some(name) = identifier(current, source) {
            out.push(name);
            continue;
        }
        match current.kind() {
            "shorthand_property_identifier_pattern" => {
                if let Some(name) = source
                    .get(current.byte_range())
                    .filter(|name| (1..=128).contains(&name.len()) && *name != "_")
                {
                    out.push(name);
                }
            }
            "pair_pattern" => {
                if let Some(value) = current.child_by_field_name("value") {
                    stack.push(value);
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = current.child_by_field_name("left") {
                    stack.push(left);
                }
            }
            "array_pattern" | "object_pattern" | "rest_pattern" => {
                let mut cursor = current.walk();
                stack.extend(current.named_children(&mut cursor));
            }
            _ => {}
        }
    }
}

fn collect_block_declarations<'a>(node: Node<'a>, source: &'a str, names: &mut Vec<&'a str>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "lexical_declaration" => {
                let mut dc = child.walk();
                for decl in child.named_children(&mut dc) {
                    if decl.kind() == "variable_declarator" {
                        if let Some(name) = decl.child_by_field_name("name") {
                            collect_pattern_names(name, source, names);
                        }
                    }
                }
            }
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration" => {
                if let Some(id) = child
                    .child_by_field_name("name")
                    .and_then(|n| identifier(n, source))
                {
                    names.push(id);
                }
            }
            _ => {}
        }
    }
}

fn block_shadowed_names<'a>(node: Node<'a>, source: &'a str) -> Vec<&'a str> {
    let mut names = Vec::new();
    match node.kind() {
        "statement_block" => collect_block_declarations(node, source, &mut names),
        "switch_body" => {
            let mut cursor = node.walk();
            for clause in node.named_children(&mut cursor) {
                if matches!(clause.kind(), "switch_case" | "switch_default") {
                    collect_block_declarations(clause, source, &mut names);
                }
            }
        }
        "catch_clause" => {
            if let Some(param) = node.child_by_field_name("parameter") {
                collect_pattern_names(param, source, &mut names);
            }
        }
        "for_statement" => {
            if let Some(init) = node
                .child_by_field_name("initializer")
                .filter(|n| n.kind() == "lexical_declaration")
            {
                let mut dc = init.walk();
                for decl in init.named_children(&mut dc) {
                    if decl.kind() == "variable_declarator" {
                        if let Some(name) = decl.child_by_field_name("name") {
                            collect_pattern_names(name, source, &mut names);
                        }
                    }
                }
            }
        }
        "for_in_statement"
            if node
                .children(&mut node.walk())
                .any(|n| matches!(n.kind(), "let" | "const")) =>
        {
            if let Some(left) = node.child_by_field_name("left") {
                collect_pattern_names(left, source, &mut names);
            }
        }
        _ => {}
    }
    names
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    /// Zero-based byte offset within the source line, as reported by Tree-sitter.
    pub column: usize,
    pub name: String,
    pub line: u32,
    pub end: u32,
    pub caller: Option<String>,
    pub call: bool,
    /// A bare callee, not an attribute or a qualified path.
    pub direct: bool,
}

fn grammar(path: &str) -> Option<(&'static str, Language)> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => ("rust", tree_sitter_rust::LANGUAGE.into()),
        "py" | "pyi" | "pyw" => ("python", tree_sitter_python::LANGUAGE.into()),
        "go" => ("go", tree_sitter_go::LANGUAGE.into()),
        "js" | "jsx" | "mjs" | "cjs" => ("javascript", tree_sitter_javascript::LANGUAGE.into()),
        "ts" | "mts" | "cts" => (
            "typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        ),
        "tsx" => ("tsx", tree_sitter_typescript::LANGUAGE_TSX.into()),
        _ => return None,
    })
}

pub fn language(path: &str) -> Option<&'static str> {
    grammar(path).map(|(name, _)| name)
}

const MAX_BYTES: usize = 512 * 1024;
pub const MAX_DEFINITIONS: usize = 1024;
const MAX_REFERENCES: usize = 4096;

pub fn parse(path: &str, bytes: &[u8]) -> Option<Facts> {
    let (_, lang) = grammar(path)?;
    if bytes.len() > MAX_BYTES || bytes.contains(&0) {
        return None;
    }
    let source = std::str::from_utf8(bytes).ok()?;
    // Ambiguous or malformed syntax can take much more work than its size
    // suggests. Limit parser operations independently of machine speed.
    let mut checks = 0;
    let mut budget = |_: &tree_sitter::ParseState| {
        checks += 1;
        if checks > 30_000 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    thread_local! {
        static PARSER: RefCell<Parser> = RefCell::new(Parser::new());
    }
    let tree = PARSER.with_borrow_mut(|parser| {
        // Don't resume a previous file that exhausted its budget.
        parser.reset();
        parser.set_language(&lang).ok()?;
        parser.parse_with_options(
            &mut |i, _| bytes.get(i..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut budget)),
        )
    })?;
    let mut facts = Facts::default();
    let exports = module_exports(tree.root_node(), source, &mut facts.aliases);
    let scope = Scope {
        exports: (!exports.is_empty()).then_some(&exports),
        ..Scope::default()
    };
    facts.visit(&mut tree.walk(), source, scope, Role::Use, 0);
    Some(facts)
}

fn identifier<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if !matches!(
        node.kind(),
        "identifier"
            | "type_identifier"
            | "field_identifier"
            | "property_identifier"
            | "private_property_identifier"
            | "shorthand_property_identifier"
    ) || !(1..=128).contains(&node.byte_range().len())
    {
        return None;
    }
    source.get(node.byte_range()).filter(|name| *name != "_")
}

// Parentheses and TypeScript assertions leave the runtime initializer intact.
fn unwrap_initializer(mut value: Node<'_>) -> Node<'_> {
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "type_assertion"
            | "non_null_expression"
            | "instantiation_expression"
    ) {
        // A prefix assertion places type arguments before the expression.
        let Some(inner) = value
            .named_children(&mut value.walk())
            .find(|n| !n.is_extra() && n.kind() != "type_arguments")
        else {
            break;
        };
        value = inner;
    }
    value
}

fn callable_initializer(value: Node<'_>) -> Option<Node<'_>> {
    let inner = unwrap_initializer(value);
    matches!(
        inner.kind(),
        "arrow_function" | "function_expression" | "generator_function" | "lambda"
    )
    .then_some(inner)
}

fn definition(node: Node<'_>, top_level: bool) -> Option<(Node<'_>, bool)> {
    let (field, callable) = match node.kind() {
        "function_item"
        | "function_definition"
        | "function_declaration"
        | "method_declaration"
        | "generator_function_declaration"
        | "method_definition" => ("name", true),
        "function_signature_item"
        | "struct_item"
        | "enum_item"
        | "union_item"
        | "trait_item"
        | "type_item"
        | "mod_item"
        | "const_item"
        | "static_item"
        | "macro_definition"
        | "class_definition"
        | "method_elem"
        | "type_spec"
        | "type_alias"
        | "class_declaration"
        | "abstract_class_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "type_alias_declaration"
        | "method_signature"
        | "abstract_method_signature"
        | "function_signature" => ("name", false),
        "const_spec" | "var_spec" if top_level => ("name", false),
        "variable_declarator"
        | "pair"
        | "field_definition"
        | "public_field_definition"
        | "assignment_expression"
        | "assignment" => {
            let (name, value) = match node.kind() {
                "pair" => ("key", "value"),
                "field_definition" => ("property", "value"),
                "assignment_expression" | "assignment" => ("left", "right"),
                _ => ("name", "value"),
            };
            if node
                .child_by_field_name(value)
                .and_then(callable_initializer)
                .is_some()
            {
                (name, true)
            } else if top_level && matches!(node.kind(), "variable_declarator" | "assignment") {
                (name, false)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some((node.child_by_field_name(field)?, callable))
}

fn hash_bytes(mut state: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        state ^= u64::from(b);
        state = state.wrapping_mul(0x100000001b3);
    }
    state ^ 0xff
}

// Comment- and whitespace-free AST fingerprint for a callable or owner name.
fn syntax_hash(root: Node<'_>, source: &str, is_rust: bool) -> u64 {
    fn visit(
        cursor: &mut TreeCursor<'_>,
        source: &str,
        is_rust: bool,
        depth: usize,
        state: u64,
    ) -> u64 {
        let node = cursor.node();
        // Keep the binding, modifiers and assignment target in the fingerprint.
        // Only normalize the callable initializer, never expressions in its body.
        if depth == 1 && matches!(cursor.field_name(), Some("value" | "right")) {
            if let Some(inner) = callable_initializer(node).filter(|&inner| inner != node) {
                return visit(&mut inner.walk(), source, is_rust, depth, state);
            }
        }
        let kind = node.kind();
        let mut hash = hash_bytes(state, kind.as_bytes());
        if depth >= 128 || !cursor.goto_first_child() {
            return hash_bytes(hash, &source.as_bytes()[node.byte_range()]);
        }
        let mut attributes = None;
        let mut pending_test = false;
        loop {
            let child = cursor.node();
            let skip = match child.kind() {
                "comment" | "line_comment" | "block_comment" | "html_comment" => true,
                "attribute_item" if is_rust => {
                    // A test guard can follow other attributes on the same item.
                    attributes.get_or_insert(hash);
                    let attr = rust_attribute(child, source);
                    pending_test |= matches!(attr, RustAttribute::Test);
                    pending_test || matches!(attr, RustAttribute::TestConfig)
                }
                "inner_attribute_item" if is_rust => {
                    matches!(rust_attribute(child, source), RustAttribute::TestConfig)
                }
                _ => {
                    let before = attributes.take().unwrap_or(hash);
                    if std::mem::take(&mut pending_test)
                        || (is_rust && rust_inner_test(child, source))
                    {
                        hash = before;
                        true
                    } else {
                        false
                    }
                }
            };
            if !skip {
                hash = visit(cursor, source, is_rust, depth + 1, hash);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
        hash_bytes(hash, b")")
    }
    visit(&mut root.walk(), source, is_rust, 0, 0xcbf29ce484222325)
}

fn declared_name<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let name = match node.kind() {
        "member_expression" => node.child_by_field_name("property")?,
        _ => node,
    };
    identifier(name, source)
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Use,
    Call,
    Tag,
    Binding,
    // Only a property defining a callable suppresses member access.
    CallableTarget,
}

// Follow only the terminal name of a callee through selectors, qualified
// paths and generics. Arguments and receivers remain ordinary references.
fn child_role(parent: &str, field: &str, role: Role) -> Role {
    match (parent, field) {
        ("call" | "call_expression", "function")
        | ("new_expression", "constructor")
        | ("macro_invocation", "macro") => Role::Call,
        ("jsx_opening_element" | "jsx_self_closing_element", "name") => Role::Tag,
        ("member_expression", "property") if role == Role::Tag => Role::Call,
        ("field_expression" | "selector_expression", "field")
        | ("attribute", "attribute")
        | ("member_expression", "property")
        | ("generic_function" | "instantiation_expression", "function")
        | ("scoped_identifier", "name")
        | ("parenthesized_expression" | "non_null_expression", "")
        | (
            "expression_list" | "tuple_pattern" | "array_pattern" | "list_pattern" | "pattern_list",
            "",
        ) => role,
        ("parameters" | "formal_parameters" | "lambda_parameters" | "closure_parameters", "")
        | (
            "typed_parameter" | "rest_pattern" | "list_splat_pattern" | "dictionary_splat_pattern",
            "",
        )
        | ("arrow_function" | "catch_clause", "parameter")
        | (
            "for_in_clause"
            | "for_statement"
            | "for_in_statement"
            | "assignment"
            | "assignment_pattern"
            | "short_var_declaration"
            | "range_clause",
            "left",
        )
        | ("pair" | "pair_pattern", "key")
        | ("pair_pattern", "value")
        | ("jsx_attribute", "")
        | ("field_definition", "property")
        | ("field_initializer", "field")
        | (_, "pattern" | "alias") => Role::Binding,
        (
            "generic_type"
            | "nested_type_identifier"
            | "scoped_type_identifier"
            | "qualified_type"
            | "struct_expression",
            "name",
        ) => Role::Use,
        (_, "name") => Role::Binding,
        _ => Role::Use,
    }
}

// The callee name often stays on an unchanged line while its arguments
// change below it. Limit the span to the nearest call or JSX opening tag.
fn call_end(mut node: Node<'_>) -> u32 {
    let line = node.start_position().row as u32 + 1;
    for _ in 0..12 {
        let Some(parent) = node.parent() else { break };
        if matches!(
            parent.kind(),
            "call"
                | "call_expression"
                | "new_expression"
                | "macro_invocation"
                | "jsx_opening_element"
                | "jsx_self_closing_element"
        ) {
            let end = parent.end_position();
            return end.row as u32 + u32::from(end.column != 0);
        }
        node = parent;
    }
    line
}

#[derive(Clone, Copy, Default)]
struct Scope<'a> {
    owner_hash: u64,
    binding_owner_hash: u64,
    caller: Option<&'a str>,
    in_callable: bool,
    modifiers: Modifiers,
    exports: Option<&'a BTreeMap<&'a str, Modifiers>>,
}

// These built-ins return the object passed to them. Follow only a single
// argument so unrelated literals in a call cannot inherit the binding.
fn wrapped_object<'a>(value: Node<'a>, source: &str) -> Option<Node<'a>> {
    if value.kind() != "call_expression" {
        return None;
    }
    let callee = unwrap_initializer(value.child_by_field_name("function")?);
    let field = |key| identifier(callee.child_by_field_name(key)?, source);
    if callee.kind() != "member_expression"
        || field("object") != Some("Object")
        || !matches!(
            field("property"),
            Some("freeze" | "seal" | "preventExtensions")
        )
    {
        return None;
    }
    let args = value.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    let mut arguments = args.named_children(&mut cursor).filter(|n| !n.is_extra());
    let arg = arguments.next()?;
    arguments.next().is_none().then_some(arg)
}

fn introduces_owner(value: Node<'_>, source: &str) -> bool {
    let mut stack = vec![value];
    let mut seen = 0usize;
    while let Some(mut node) = stack.pop() {
        seen += 1;
        if seen > 64 {
            return false;
        }
        node = unwrap_initializer(node);
        while let Some(inner) = wrapped_object(node, source) {
            node = unwrap_initializer(inner);
        }
        match node.kind() {
            "object" | "class" => return true,
            "ternary_expression" | "conditional_expression" => {
                if let Some(c) = node.child_by_field_name("consequence") {
                    stack.push(c);
                }
                if let Some(a) = node.child_by_field_name("alternative") {
                    stack.push(a);
                }
            }
            "binary_expression" | "logical_expression" => {
                if let Some(l) = node.child_by_field_name("left") {
                    stack.push(l);
                }
                if let Some(r) = node.child_by_field_name("right") {
                    stack.push(r);
                }
            }
            _ => {}
        }
    }
    false
}

fn is_type_checking_expr(node: Node<'_>, source: &str) -> bool {
    let mut stack = vec![node];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        seen += 1;
        if seen > 64 {
            return false;
        }
        match current.kind() {
            "parenthesized_expression" => {
                if let Some(inner) = current.named_child(0) {
                    stack.push(inner);
                }
            }
            "identifier" => {
                if source.get(current.byte_range()) == Some("TYPE_CHECKING") {
                    return true;
                }
            }
            "attribute" => {
                let obj = current
                    .child_by_field_name("object")
                    .and_then(|n| identifier(n, source));
                let attr = current
                    .child_by_field_name("attribute")
                    .and_then(|n| identifier(n, source));
                if obj == Some("typing") && attr == Some("TYPE_CHECKING") {
                    return true;
                }
            }
            "boolean_operator" => {
                let op = current
                    .child_by_field_name("operator")
                    .and_then(|n| source.get(n.byte_range()));
                if op == Some("and") {
                    if let Some(left) = current.child_by_field_name("left") {
                        stack.push(left);
                    }
                    if let Some(right) = current.child_by_field_name("right") {
                        stack.push(right);
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn python_type_checking_guard(node: Node<'_>, source: &str) -> Option<bool> {
    if !node
        .child_by_field_name("consequence")
        .is_some_and(|n| n.kind() == "block")
    {
        return None;
    }
    let mut cond = node.child_by_field_name("condition")?;
    while cond.kind() == "parenthesized_expression" {
        cond = cond.named_child(0)?;
    }
    if is_type_checking_expr(cond, source) {
        return Some(true);
    }
    if cond.kind() == "not_operator" {
        let arg = cond.child_by_field_name("argument")?;
        if is_type_checking_expr(arg, source) {
            return Some(false);
        }
    }
    None
}

// Fold only scope identifiers into the path. Hashing a whole class would
// make one changed method appear to change every other method in the class.
fn owner_scope(mut parent: u64, node: Node<'_>, source: &str, include_branches: bool) -> u64 {
    if include_branches {
        if let Some(enclosing) = node.parent().filter(|p| p.kind() == "ternary_expression") {
            if enclosing
                .child_by_field_name("consequence")
                .is_some_and(|n| n.id() == node.id())
            {
                parent = hash_bytes(parent, b"ternary_consequence");
            } else if enclosing
                .child_by_field_name("alternative")
                .is_some_and(|n| n.id() == node.id())
            {
                parent = hash_bytes(parent, b"ternary_alternative");
            }
        }
    }
    let extend = |scope, name| hash_bytes(scope, &syntax_hash(name, source, false).to_le_bytes());
    let field = |key| node.child_by_field_name(key);
    let owns_methods = |key| field(key).is_some_and(|value| introduces_owner(value, source));
    let name = match node.kind() {
        // Hash guards, never branch contents or positions. Python has
        // explicit elif clauses, while JS/TS nest an if under the else.
        "if_statement" | "elif_clause" | "ternary_expression" => {
            if !include_branches {
                return parent;
            }
            let branch = hash_bytes(parent, node.kind().as_bytes());
            return field("condition").map_or(branch, |guard| extend(branch, guard));
        }
        "else_clause" if node.parent().is_some_and(|p| p.kind() == "if_statement") => {
            return if include_branches {
                hash_bytes(parent, b"else_clause")
            } else {
                parent
            };
        }
        "switch_statement" => {
            if !include_branches {
                return parent;
            }
            let branch = hash_bytes(parent, b"switch_statement");
            return field("value").map_or(branch, |disc| extend(branch, disc));
        }
        "switch_case" => {
            if !include_branches {
                return parent;
            }
            let branch = hash_bytes(parent, b"switch_case");
            return field("value").map_or(branch, |val| extend(branch, val));
        }
        "switch_default" => {
            return if include_branches {
                hash_bytes(parent, b"switch_default")
            } else {
                parent
            };
        }
        "class"
        | "class_declaration"
        | "abstract_class_declaration"
        | "class_definition"
        | "interface_declaration"
        | "internal_module"
        | "module"
        | "mod_item"
        | "trait_item"
        | "struct_item"
        | "type_spec" => field("name"),
        "impl_item" => {
            let scope = field("trait").map_or(parent, |t| extend(parent, t));
            return field("type").map_or(scope, |ty| extend(scope, ty));
        }
        "method_declaration" => field("receiver").and_then(|params| {
            params
                .named_children(&mut params.walk())
                .find(|child| child.kind() == "parameter_declaration")
                .and_then(|param| param.child_by_field_name("type"))
        }),
        "variable_declarator" | "pair" | "field_definition" | "public_field_definition"
            if owns_methods("value") =>
        {
            field("name")
                .or_else(|| field("key"))
                .or_else(|| field("property"))
        }
        "assignment_expression" if owns_methods("right") => field("left"),
        // The terminal property is the callable's name. Its receiver
        // distinguishes prototype methods from same-named module bindings.
        "assignment_expression" if field("right").and_then(callable_initializer).is_some() => {
            field("left")
                .filter(|left| left.kind() == "member_expression")
                .and_then(|left| left.child_by_field_name("object"))
        }
        _ => None,
    };
    name.map_or(parent, |name| extend(parent, name))
}

// Tree-sitter keeps nested parentheses and literals in separate nodes, so
// only commas directly inside this token tree separate predicates.
fn cfg_requires_test(op: &str, args: Node<'_>, source: &str, depth: usize) -> bool {
    if depth >= 128 || (depth > 0 && !matches!(op, "all" | "any")) {
        return false;
    }
    let mut cursor = args.walk();
    let tokens: Vec<_> = args
        .children(&mut cursor)
        .filter(|n| !n.is_extra() && !matches!(n.kind(), "(" | ")"))
        .collect();
    let mut predicates = tokens.split(|n| n.kind() == ",").filter(|p| !p.is_empty());
    let requires_test = |predicate: &[Node<'_>]| match predicate {
        [name] => &source[name.byte_range()] == "test",
        [name, group] if group.kind() == "token_tree" => {
            cfg_requires_test(&source[name.byte_range()], *group, source, depth + 1)
        }
        _ => false,
    };
    match op {
        "cfg_attr" => predicates.next().is_some_and(requires_test),
        "all" => predicates.any(requires_test),
        "any" => predicates.next().is_some_and(requires_test) && predicates.all(requires_test),
        _ => predicates.next().is_some_and(requires_test) && predicates.next().is_none(),
    }
}

enum RustAttribute {
    Test,
    TestConfig,
    RuntimeConfig,
    Other,
}

fn first_non_extra(node: Node<'_>) -> Option<Node<'_>> {
    node.named_children(&mut node.walk())
        .find(|n| !n.is_extra())
}

fn rust_attribute(item: Node<'_>, source: &str) -> RustAttribute {
    let Some(attr) = first_non_extra(item) else {
        return RustAttribute::Other;
    };
    let Some(path) = first_non_extra(attr) else {
        return RustAttribute::Other;
    };
    let name = &source[path.byte_range()];
    match name {
        "cfg" | "cfg_attr" => {
            let only_tests = attr
                .child_by_field_name("arguments")
                .is_some_and(|args| cfg_requires_test(name, args, source, 0));
            match (name, only_tests) {
                ("cfg", true) => RustAttribute::Test,
                // cfg_attr(test, ...) affects test builds but leaves the item available.
                (_, true) => RustAttribute::TestConfig,
                _ => RustAttribute::RuntimeConfig,
            }
        }
        _ if name
            .rsplit("::")
            .next()
            .is_some_and(|last| last.trim() == "test") =>
        {
            RustAttribute::Test
        }
        _ => RustAttribute::Other,
    }
}

// Check the body before hashing its declaration or statement wrapper.
fn rust_inner_test(node: Node<'_>, source: &str) -> bool {
    let body = match node.kind() {
        "mod_item" | "foreign_mod_item" | "impl_item" | "trait_item" | "function_item" => {
            node.child_by_field_name("body")
        }
        "expression_statement" => first_non_extra(node).filter(|n| n.kind() == "block"),
        "block" => Some(node),
        _ => None,
    };
    let Some(body) = body else { return false };
    body.named_children(&mut body.walk())
        .filter(|n| !n.is_extra())
        .take_while(|n| n.kind() == "inner_attribute_item")
        .any(|attr| matches!(rust_attribute(attr, source), RustAttribute::Test))
}

// Collect public names before visiting declarations. A local export list can
// precede or follow its bindings, and order within the list is immaterial.
fn module_exports<'a>(
    root: Node<'_>,
    source: &'a str,
    aliases: &mut BTreeMap<String, Vec<String>>,
) -> BTreeMap<&'a str, Modifiers> {
    let mut exports = BTreeMap::<_, Modifiers>::new();
    if root.kind() != "program" {
        return exports;
    }
    let mut names = BTreeSet::new();
    let binding = |item: Node<'_>| identifier(item.child_by_field_name("name")?, source);
    let type_only = |node: Node<'_>| {
        node.children(&mut node.walk())
            .any(|n| matches!(n.kind(), "type" | "typeof"))
    };
    for stmt in root.named_children(&mut root.walk()) {
        if stmt.kind() != "export_statement"
            || stmt.child_by_field_name("source").is_some()
            || type_only(stmt)
        {
            continue;
        }
        if let Some(decl) = stmt.child_by_field_name("declaration") {
            match decl.kind() {
                "lexical_declaration" | "variable_declaration" => {
                    for name in decl.named_children(&mut decl.walk()).filter_map(binding) {
                        names.insert((name, name));
                    }
                }
                "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "abstract_class_declaration"
                | "internal_module" => {
                    if let Some(name) = binding(decl) {
                        let default = stmt
                            .children(&mut stmt.walk())
                            .any(|n| n.kind() == "default");
                        names.insert((name, if default { "default" } else { name }));
                    }
                }
                _ => {}
            }
        } else if let Some(value) = stmt.child_by_field_name("value") {
            if let Some(name) = identifier(unwrap_initializer(value), source) {
                names.insert((name, "default"));
            }
        } else if let Some(clause) = first_non_extra(stmt).filter(|n| n.kind() == "export_clause") {
            for item in clause.named_children(&mut clause.walk()) {
                if item.kind() != "export_specifier" || type_only(item) {
                    continue;
                }
                let Some(name) = binding(item) else { continue };
                let alias = item.child_by_field_name("alias").map_or(name, |n| {
                    let text = &source[n.byte_range()];
                    text.strip_prefix(['\'', '"'])
                        .and_then(|s| s.strip_suffix(['\'', '"']))
                        .unwrap_or(text)
                });
                names.insert((name, alias));
            }
        }
    }
    for (local, public) in names {
        exports.entry(local).or_default().include(public.as_bytes());
        // Quoted exports may be arbitrary strings. Keep the same size
        // and single-line bounds as identifiers used in index excerpts.
        if local != public && public.len() <= 128 && !public.chars().any(char::is_control) {
            aliases
                .entry(local.to_owned())
                .or_default()
                .push(public.to_owned());
        }
    }
    exports
}

// Relevant syntax outside a callable's own node, inherited by enclosed methods.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    test_only: bool,
    hash: Option<u64>,
}

impl Modifiers {
    fn include(&mut self, bytes: &[u8]) {
        self.hash = Some(hash_bytes(self.hash.unwrap_or_default(), bytes));
    }

    fn apply_rust_attribute(&mut self, item: Node<'_>, source: &str) {
        match rust_attribute(item, source) {
            RustAttribute::Test => self.test_only = true,
            RustAttribute::RuntimeConfig => {
                self.include(&syntax_hash(item, source, false).to_le_bytes());
            }
            RustAttribute::TestConfig | RustAttribute::Other => {}
        }
    }
}

impl Facts {
    pub fn aliases(&self, definition: &Definition) -> &[String] {
        if definition.exported {
            if let Some(names) = self.aliases.get(&definition.name) {
                return names;
            }
        }
        &[]
    }

    pub fn direct_calls(&self) -> BTreeSet<(u32, usize)> {
        self.references
            .iter()
            .filter(|r| r.direct)
            .map(|r| (r.line, r.column))
            .collect()
    }

    fn visit(
        &mut self,
        cursor: &mut TreeCursor<'_>,
        source: &str,
        scope: Scope<'_>,
        role: Role,
        depth: usize,
    ) {
        let Scope {
            owner_hash,
            binding_owner_hash,
            caller,
            in_callable,
            mut modifiers,
            exports,
        } = scope;
        let node = cursor.node();
        let kind = node.kind();
        if depth >= 128
            || !node.is_named()
            || matches!(
                kind,
                "import_statement"
                    | "import_from_statement"
                    | "import_declaration"
                    | "use_declaration"
                    | "jsx_closing_element"
                    | "comment"
                    | "line_comment"
                    | "block_comment"
                    | "attribute_item"
            )
        {
            return;
        }
        if matches!(kind, "return_statement" | "arrow_function")
            && self.returned_objects.len() < MAX_DEFINITIONS
        {
            let value = if kind == "arrow_function" {
                node.child_by_field_name("body")
            } else {
                node.named_child(0)
            };
            if let Some(value) = value {
                let object = if value.kind() == "parenthesized_expression" {
                    value.named_child(0)
                } else {
                    Some(value)
                };
                if let Some(obj) = object.filter(|n| matches!(n.kind(), "object" | "dictionary")) {
                    self.returned_objects.push((
                        obj.start_position().row as u32 + 1,
                        obj.end_position().row as u32 + 1,
                    ));
                }
            }
        }
        if let Some(name) = identifier(node, source) {
            let call = match role {
                Role::Binding | Role::CallableTarget => return,
                Role::Use => false,
                // Lowercase JSX names refer to intrinsic tags like <div>.
                Role::Tag if name.as_bytes()[0].is_ascii_lowercase() => return,
                Role::Tag | Role::Call => true,
            };
            // Reserve the final quarter of a busy file's budget for calls.
            let limit = if call {
                MAX_REFERENCES
            } else {
                MAX_REFERENCES * 3 / 4
            };
            if self.references.len() < limit {
                self.references.push(Reference {
                    column: node.start_position().column,
                    name: name.to_owned(),
                    line: node.start_position().row as u32 + 1,
                    end: if call {
                        call_end(node)
                    } else {
                        node.start_position().row as u32 + 1
                    },
                    caller: caller.map(str::to_owned),
                    call,
                    direct: call
                        && node.parent().is_some_and(|p| {
                            matches!(
                                p.kind(),
                                "call"
                                    | "call_expression"
                                    | "new_expression"
                                    | "generic_function"
                                    | "jsx_opening_element"
                                    | "jsx_self_closing_element"
                            )
                        }),
                });
            }
            return;
        }
        if self.members.len() < 128 {
            if let Some(access) = member(node, source, role) {
                self.members.push(access);
            }
        }
        let owner_hash = if in_callable {
            owner_hash
        } else {
            owner_scope(owner_hash, node, source, true)
        };
        let binding_owner_hash = if in_callable {
            binding_owner_hash
        } else {
            owner_scope(binding_owner_hash, node, source, false)
        };
        // Only module bindings receive the complete, normalized export set.
        // Their methods inherit it without matching unrelated namesakes.
        let export = exports.and_then(|map| {
            // A separately assigned module binding has a bare identifier
            // on the left. A member with the same spelling is unrelated.
            let field = if kind == "assignment_expression" {
                "left"
            } else {
                "name"
            };
            let name = identifier(node.child_by_field_name(field)?, source)?;
            map.get(name)
        });
        if let Some(export) = export {
            modifiers = *export;
        }
        let declared = definition(node, caller.is_none());
        let declared_node = declared.map(|(n, _)| n);
        let mut next_caller = caller;
        let next_in_callable = in_callable
            || declared.is_some_and(|(_, callable)| callable)
            || matches!(
                kind,
                "function_item"
                    | "function_definition"
                    | "function_declaration"
                    | "method_declaration"
                    | "generator_function_declaration"
                    | "method_definition"
                    | "arrow_function"
                    | "function_expression"
                    | "generator_function"
                    | "lambda"
                    | "closure_expression"
                    | "func_literal"
            );
        if let Some((decl_node, callable)) = declared {
            if let Some(name) = declared_name(decl_node, source) {
                next_caller = Some(name);
                if self.definitions.len() < MAX_DEFINITIONS {
                    let end = node.end_position();
                    self.definitions.push(Definition {
                        name: name.to_owned(),
                        exported: export.is_some(),
                        start: node.start_position().row as u32 + 1,
                        end: end.row as u32 + u32::from(end.column != 0),
                        callable,
                        nested: in_callable,
                        test_only: modifiers.test_only
                            || (kind == "function_item" && rust_inner_test(node, source)),
                        line_verifiable: line_verifiable(source, node.start_byte()),
                        owner_hash,
                        binding_owner_hash,
                        body_hash: if callable && !in_callable {
                            let hash_node = if kind == "function_definition" {
                                node.parent()
                                    .filter(|p| p.kind() == "decorated_definition")
                                    .unwrap_or(node)
                            } else {
                                node
                            };
                            let hash = syntax_hash(hash_node, source, kind == "function_item");
                            modifiers
                                .hash
                                .map_or(hash, |extra| hash_bytes(hash, &extra.to_le_bytes()))
                        } else {
                            0
                        },
                    });
                }
            }
        }
        if cursor.goto_first_child() {
            let filtered_exports;
            let exports = exports.filter(|_| {
                !next_in_callable
                    && matches!(
                        kind,
                        "program"
                            | "export_statement"
                            | "lexical_declaration"
                            | "variable_declaration"
                            | "expression_statement"
                            | "statement_block"
                            | "if_statement"
                            | "else_clause"
                            | "switch_statement"
                            | "switch_body"
                            | "switch_case"
                            | "switch_default"
                            | "try_statement"
                            | "catch_clause"
                            | "finally_clause"
                            | "for_statement"
                            | "for_in_statement"
                            | "while_statement"
                            | "do_statement"
                            | "labeled_statement"
                            | "parenthesized_expression"
                            | "sequence_expression"
                            | "ternary_expression"
                            | "binary_expression"
                            | "logical_expression"
                    )
            });
            let exports = match exports {
                Some(map) => {
                    let shadowed = block_shadowed_names(node, source);
                    if shadowed.iter().any(|name| map.contains_key(name)) {
                        let mut reduced = map.clone();
                        for name in shadowed {
                            reduced.remove(name);
                        }
                        filtered_exports = Some(reduced);
                        filtered_exports.as_ref().filter(|m| !m.is_empty())
                    } else {
                        Some(map)
                    }
                }
                None => None,
            };
            let type_checking = matches!(kind, "if_statement" | "elif_clause")
                .then(|| python_type_checking_guard(node, source))
                .flatten();
            let consequence_id = type_checking
                .and_then(|_| node.child_by_field_name("consequence"))
                .map(|n| n.id());
            // Rust outer attributes are siblings of the declaration they govern.
            // Keep stacked attributes across comments, then consume them once.
            // Inner attributes precede the contents of their enclosing scope.
            let mut enclosing = modifiers;
            let mut pending = modifiers;
            loop {
                let child = cursor.node();
                match child.kind() {
                    // Keep inline modifiers for anonymous and nested exports
                    // without a matching named module binding.
                    "export" | "default" if kind == "export_statement" => {
                        enclosing.include(child.kind().as_bytes());
                        pending = enclosing;
                    }
                    "inner_attribute_item" => {
                        enclosing.apply_rust_attribute(child, source);
                        pending = enclosing;
                    }
                    "attribute_item" => pending.apply_rust_attribute(child, source),
                    "line_comment" | "block_comment" => {}
                    _ => {
                        let mut child_modifiers = pending;
                        if let Some(positive) = type_checking {
                            if (positive && Some(child.id()) == consequence_id)
                                || (!positive && child.kind() == "else_clause")
                            {
                                child_modifiers.test_only = true;
                            }
                        }
                        let child_scope = Scope {
                            owner_hash,
                            binding_owner_hash,
                            caller: next_caller,
                            in_callable: next_in_callable,
                            modifiers: child_modifiers,
                            exports,
                        };
                        pending = enclosing;
                        if Some(child) == declared_node {
                            // Only the name or property is bound. Evaluate the receiver
                            // and computed keys in the scope outside the new callable.
                            let target = if child.kind() == "member_expression"
                                && declared.is_some_and(|(_, callable)| callable)
                            {
                                Role::CallableTarget
                            } else {
                                Role::Binding
                            };
                            self.visit(cursor, source, scope, target, depth + 1);
                        } else {
                            let field = cursor.field_name().unwrap_or_default();
                            self.visit(
                                cursor,
                                source,
                                child_scope,
                                child_role(kind, field, role),
                                depth + 1,
                            );
                        }
                    }
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            cursor.goto_parent();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(facts: &Facts) -> Vec<(&str, u32, Option<&str>)> {
        facts
            .references
            .iter()
            .filter(|r| r.call)
            .map(|r| (r.name.as_str(), r.line, r.caller.as_deref()))
            .collect()
    }

    #[test]
    fn callable_owners_distinguish_named_scopes_and_receivers() {
        for (path, source) in [
            ("client.js", "const live = { connect() {} }; const sandbox = { connect() {} };"),
            ("client.js", "Live.prototype.connect = () => 1; Sandbox.prototype.connect = () => 1;"),
            ("client.ts", "namespace Live { class Client { connect() {} } } namespace Sandbox { class Client { connect() {} } }"),
            ("client.rs", "impl Live { fn connect() {} } impl Sandbox { fn connect() {} }"),
            ("client.go", "package client\nfunc (x *Live) connect() {}\nfunc (x *Sandbox) connect() {}"),
            ("client.py", "class Live:\n    def connect(self): pass\nclass Sandbox:\n    def connect(self): pass\n"),
        ] {
            let facts = parse(path, source.as_bytes()).unwrap();
            let owners: Vec<_> = facts.definitions.iter().filter(|d| d.name == "connect").map(|d| d.owner_hash).collect();
            assert_eq!(owners.len(), 2, "{path}");
            assert_ne!(owners[0], owners[1], "{path}");
        }
    }

    #[test]
    fn transparent_initializers_preserve_method_owners() {
        let owners = |path: &str, src: &str| {
            parse(path, src.as_bytes())
                .unwrap()
                .definitions
                .into_iter()
                .filter(|d| d.callable)
                .map(|d| d.owner_hash)
                .collect::<Vec<_>>()
        };
        for (path, source, wrapped) in [
            ("api.js", "const api = VALUE;", "(/* note */ VALUE)"),
            (
                "api.ts",
                "const api = VALUE;",
                "(VALUE as const) satisfies Api",
            ),
            ("api.ts", "exports.api = VALUE;", "<Api> /* note */ VALUE"),
            (
                "api.tsx",
                "class Client { api = VALUE; }",
                "(VALUE as Api)!",
            ),
            ("api.js", "const clients = { api: VALUE };", "((VALUE))"),
            ("api.js", "const api = VALUE;", "Object.freeze(VALUE)"),
            (
                "api.ts",
                "exports.api = VALUE;",
                "(Object.freeze<Api>(/* adapter */ VALUE as const,)) satisfies Api",
            ),
            (
                "api.tsx",
                "const clients = { api: VALUE };",
                "Object.seal(Object.preventExtensions(VALUE))",
            ),
        ] {
            let object = "{ connect() {}, query() {} }";
            let plain = owners(path, &source.replace("VALUE", object));
            assert_eq!(plain.len(), 2);
            assert_eq!(
                plain,
                owners(
                    path,
                    &source.replace("VALUE", &wrapped.replace("VALUE", object))
                ),
                "{source} with {wrapped}"
            );
        }
        for call in [
            "factory",
            "factory.freeze",
            "Object.keys",
            "Object.freeze.bind",
        ] {
            let source = format!("const api = {call}({{ connect() {{}} }});");
            assert_eq!(owners("api.js", &source), [0], "{source}");
        }
        let extra = "const api = Object.freeze({}, { connect() {} });";
        assert_eq!(owners("api.js", extra), [0]);
        let plain = owners("api.ts", "const api = class { connect() {} };");
        assert_eq!(
            plain,
            owners("api.ts", "const api = (class { connect() {} }) as Client;")
        );
        assert_ne!(
            plain,
            owners("api.ts", "const other = (class { connect() {} });")
        );
    }

    #[test]
    fn js_export_modifiers_only_affect_enclosed_callables() {
        for path in ["api.js", "api.ts", "api.tsx"] {
            let hashes = |src: &str| {
                parse(path, src.as_bytes())
                    .unwrap()
                    .definitions
                    .into_iter()
                    .filter(|d| d.callable && !d.nested)
                    .map(|d| d.body_hash)
                    .collect::<Vec<_>>()
            };
            let plain = hashes("function connect() {} function query() {}");
            let named = hashes("export function connect() {} function query() {}");
            let default = hashes("export default function connect() {} function query() {}");
            assert_eq!(plain.len(), 2);
            assert_ne!(plain[0], named[0], "{path}");
            assert_ne!(named[0], default[0], "{path}");
            assert_eq!(plain[1], named[1], "{path}");
            assert_eq!(plain[1], default[1], "{path}");
            assert_eq!(
                named,
                hashes("export /* default */ function connect() {} function query() {}")
            );

            for binding in [
                "const connect = () => 1, query = () => 2;",
                "class Api { connect() { return 1; } query() { return 2; } }",
            ] {
                let plain = hashes(binding);
                let exported = hashes(&format!("export {binding}"));
                let edited = hashes(&format!("export {}", binding.replace('1', "3")));
                assert_eq!(plain.len(), 2);
                assert_ne!(plain[0], exported[0], "{path} {binding}");
                assert_ne!(plain[1], exported[1], "{path} {binding}");
                assert_ne!(exported[0], edited[0], "{path} {binding}");
                assert_eq!(exported[1], edited[1], "{path} {binding}");
            }
        }
    }

    #[test]
    fn local_export_lists_track_public_names_at_module_scope() {
        let hashes = |src: &str| {
            parse("api.ts", src.as_bytes())
                .unwrap()
                .definitions
                .into_iter()
                .filter(|d| d.callable && !d.nested)
                .map(|d| d.body_hash)
                .collect::<Vec<_>>()
        };
        let local = "function connect() {} const query = () => {}; class Api { connect() {} }";
        let plain = hashes(local);
        assert_eq!(plain.len(), 3);
        let named = hashes(&format!("export {{ query, connect as connect }}; {local}"));
        assert_ne!(named[0], plain[0]);
        assert_ne!(named[1], plain[1]);
        assert_eq!(named[2], plain[2]);
        assert_eq!(
            named,
            hashes(
                "export function connect() {} export const query = () => {}; class Api { connect() {} }"
            )
        );
        assert_eq!(
            hashes("export default class Api { connect() {} }"),
            hashes("class Api { connect() {} } export { Api as default };")
        );
        assert_eq!(
            hashes("export default function connect() {} export { connect };"),
            hashes("export function connect() {} export { connect as default };")
        );
        let aliases = hashes(&format!(
            "{local} export {{ connect as open, connect as start }};"
        ));
        assert_ne!(aliases[0], named[0]);
        assert_eq!(aliases[1..], plain[1..]);
        assert_eq!(
            aliases,
            hashes(&format!(
                "{local} export {{connect as start}}; export {{connect as open}};"
            ))
        );
        assert_ne!(
            aliases,
            hashes(&format!("{local} export {{ connect as open }};"))
        );
        let mixed = hashes(&format!("{local} export {{ connect, type query }};"));
        assert_eq!(mixed[0], named[0]);
        assert_eq!(mixed[1..], plain[1..]);
        for clause in [
            "export { connect, query } from './other';",
            "export type { connect, query };",
            "export { type connect, type query };",
            "export type connect = string; export interface query {}",
        ] {
            assert_eq!(plain, hashes(&format!("{local} {clause}")), "{clause}");
        }
    }

    #[test]
    fn wrapped_callable_initializers_preserve_identity_and_track_body_edits() {
        let fingerprint = |path: &str, src: &str| {
            let facts = parse(path, src.as_bytes()).unwrap();
            let def = facts
                .definitions
                .iter()
                .find(|d| d.name == "connect")
                .unwrap();
            assert!(def.callable && !def.nested, "{src}");
            (def.owner_hash, def.body_hash)
        };
        for (path, plain, wrapped) in [
            (
                "api.js",
                "const connect = x => load(x);",
                "const connect = (/* note */ x => load(x));",
            ),
            (
                "api.js",
                "const api = { connect: function() { return load(); } };",
                "const api = { connect: ((function() { return load(); })) };",
            ),
            (
                "api.ts",
                "exports.connect = function*() { yield load(); };",
                "exports.connect = <Factory> (function*() { yield load(); });",
            ),
            (
                "api.tsx",
                "class Api { connect = x => load(x); }",
                "class Api { connect = ((x => load(x)) as Handler)! satisfies Handler; }",
            ),
            (
                "api.py",
                "connect = lambda x: load(x)",
                "connect = (lambda x: load(x))",
            ),
        ] {
            let before = fingerprint(path, plain);
            assert_eq!(before, fingerprint(path, wrapped), "{wrapped}");
            let edited = wrapped.replace("load", "save");
            assert_ne!(before, fingerprint(path, &edited), "{edited}");
        }
        assert_ne!(
            fingerprint("api.js", "exports.connect = (x => x);"),
            fingerprint("api.js", "client.connect = (x => x);")
        );
    }

    #[test]
    fn test_only_cfg_attr_preserves_runtime_statements() {
        let hash = |attr, call| {
            let src = format!("fn connect() {{ {attr} let client = {call}(); }}");
            parse("client.rs", src.as_bytes()).unwrap().definitions[0].body_hash
        };
        let plain = hash("", "open");
        for attr in [
            "#[cfg_attr(test, allow(unused_variables))]",
            "#[cfg_attr(all(test, unix), allow(unused_variables))]",
            "#![cfg_attr(test, allow(unused_variables))]",
        ] {
            assert_eq!(plain, hash(attr, "open"), "{attr}");
            assert_ne!(plain, hash(attr, "close"), "{attr}");
        }
        let runtime = "#[cfg_attr(unix, allow(unused_variables))]";
        assert_ne!(plain, hash(runtime, "open"));
        assert_eq!(
            hash(runtime, "open"),
            hash(
                "#[cfg_attr(unix, allow(unused_variables))] #[cfg_attr(test, allow(dead_code))]",
                "open"
            )
        );
    }

    #[test]
    fn go_receiver_comments_preserve_method_identity() {
        let hashes = |receiver: &str| {
            let src = format!("package api\nfunc ({receiver}) Query() {{}}");
            let facts = parse("api.go", src.as_bytes()).unwrap();
            let method = &facts.definitions[0];
            (method.owner_hash, method.body_hash)
        };
        for receiver in ["c Client", "c *Client", "*Client"] {
            let plain = hashes(receiver);
            assert_ne!(plain.0, 0);
            assert_eq!(plain, hashes(&format!("/* receiver */ {receiver}")));
        }
    }

    #[test]
    fn rust_runtime_configuration_follows_the_guarded_declaration() {
        let hashes = |attrs, owner| {
            let src = format!(
                "{owner} impl Client {{ {attrs} fn connect() {{}} fn query() {{}} }} fn outside() {{}}"
            );
            parse("client.rs", src.as_bytes())
                .unwrap()
                .definitions
                .into_iter()
                .filter(|d| d.callable && !d.test_only)
                .map(|d| d.body_hash)
                .collect::<Vec<_>>()
        };
        let plain = hashes("", "");
        let native = r#"#[cfg(feature = "native")]"#;
        let guarded = hashes(native, "");
        assert_ne!(guarded[0], plain[0]);
        assert_eq!(guarded[1..], plain[1..]);
        assert_eq!(
            guarded,
            hashes(
                r#"#[/* note */ cfg(feature="native")] /* note */ #[allow(unused)]"#,
                ""
            )
        );
        assert_ne!(guarded, hashes(r#"#[cfg(feature = "remote")]"#, ""));
        assert_ne!(plain, hashes("#[cfg_attr(unix, inline)]", ""));
        assert_eq!(plain, hashes("#[cfg_attr(test, inline)]", ""));
        assert_eq!(plain[1..], hashes("#[cfg(test)]", ""));
        let scoped = hashes("", native);
        assert_ne!(scoped[0], plain[0]);
        assert_ne!(scoped[1], plain[1]);
        assert_eq!(scoped[2], plain[2]);
    }

    #[test]
    fn rust_inner_test_guards_exclude_entire_nested_items_from_hashes() {
        let hash = |item| {
            let src = format!("fn connect() {{ {item} live(); }}");
            parse("client.rs", src.as_bytes()).unwrap().definitions[0].body_hash
        };
        for item in [
            "mod nested { #![cfg(test)] fn local() {} }",
            "#[allow(unused)] mod nested { /* note */ #![allow(unused)] #![cfg(all(test, unix))] }",
            "fn local() { #![cfg(test)] exercise(); }",
            "{ #![cfg(test)] exercise(); }",
        ] {
            assert_eq!(hash(""), hash(item), "{item}");
        }
        assert_ne!(hash(""), hash("mod nested { #![cfg(unix)] fn local() {} }"));
        let facts = parse("client.rs", b"fn connect() { #![cfg(test)] live(); }").unwrap();
        assert!(facts.definitions[0].test_only);
    }

    #[test]
    fn rust_cfg_must_require_test_in_every_enabled_configuration() {
        for (guard, expected) in [
            ("#[cfg(all(test, unix))]", true),
            ("#[cfg(any(test, all(unix, test),))]", true),
            ("#[cfg(all(feature = \"a,b\", /* reason */ test))]", true),
            ("#[cfg(any())]", false),
            ("#[cfg(not(test))]", false),
            ("#[cfg(any(test, feature = \"bench\"))]", false),
            ("#[cfg_attr(test, allow(dead_code))]", false),
        ] {
            let source = format!("{guard} mod m {{ fn guarded() {{}} }} fn outside() {{}}");
            let facts = parse("lib.rs", source.as_bytes()).unwrap();
            let guarded = facts
                .definitions
                .iter()
                .find(|d| d.name == "guarded")
                .unwrap();
            assert_eq!(guarded.test_only, expected, "{guard}");
            assert!(facts
                .definitions
                .iter()
                .any(|d| d.name == "outside" && !d.test_only));
        }
    }

    #[test]
    fn rust_inner_test_guards_apply_to_the_whole_enclosing_scope() {
        let src = "mod m { #![cfg(all(test, unix))] fn first() {} fn second() {} } fn outside() {}";
        let facts = parse("lib.rs", src.as_bytes()).unwrap();
        let marked: Vec<_> = facts
            .definitions
            .iter()
            .filter(|d| d.test_only)
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(marked, ["first", "second"]);
        let file = parse("lib.rs", b"#![cfg(test)] fn first() {} fn second() {}").unwrap();
        assert_eq!(file.definitions.len(), 2);
        assert!(file.definitions.iter().all(|d| d.test_only));
    }

    #[test]
    fn rust_test_attributes_mark_only_their_scope_and_keep_syntax_evidence() {
        let src = r#"
#[cfg( test )]
mod tests {
    fn round_trip() { encode(); }
    impl Thing { fn helper(&self) {} }
}
#[test]
#[ignore]
// still attached to the next function
fn rejects_invalid_input() { reject(); }
#[tokio::test(flavor = "current_thread")]
async fn async_case() {}
#[cfg(not(test))]
fn runtime() { #[test] fn local_case() {} }
fn trailing() {}
"#;
        let facts = parse("lib.rs", src.as_bytes()).unwrap();
        let marked: Vec<_> = facts
            .definitions
            .iter()
            .filter(|d| d.test_only)
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(
            marked,
            [
                "tests",
                "round_trip",
                "helper",
                "rejects_invalid_input",
                "async_case",
                "local_case"
            ]
        );
        assert!(facts
            .definitions
            .iter()
            .any(|d| d.name == "runtime" && !d.test_only));
        assert!(facts
            .references
            .iter()
            .any(|r| r.name == "encode" && r.caller.as_deref() == Some("round_trip")));
        assert!(facts
            .references
            .iter()
            .any(|r| r.name == "reject" && r.call));
    }

    #[test]
    fn rust_paths_generics_and_methods() {
        let src = r#"struct Request {}
impl Request {
    fn run(&self, client: Client) {
        // pretend();
        let result = config::load::<Settings>("pretend()");
        client.send(result);
    }
}"#;
        let facts = parse("lib.rs", src.as_bytes()).unwrap();
        assert_eq!(
            facts
                .definitions
                .iter()
                .map(|d| (d.name.as_str(), d.start, d.end, d.callable, d.nested))
                .collect::<Vec<_>>(),
            [("Request", 1, 1, false, false), ("run", 3, 7, true, false)]
        );
        assert_eq!(
            calls(&facts),
            [("load", 5, Some("run")), ("send", 6, Some("run"))]
        );
        assert!(facts
            .references
            .iter()
            .any(|r| r.name == "Settings" && !r.call));
        assert!(!facts
            .references
            .iter()
            .any(|r| matches!(r.name.as_str(), "pretend" | "run")));
    }

    #[test]
    fn python_attribute_writes_are_members_without_becoming_field_reads() {
        let src = b"def reset(self):\n    self.cards = []\n    self.refresh()\n";
        let facts = parse("board.py", src).unwrap();
        let accesses: Vec<_> = facts
            .members
            .iter()
            .map(|m| (m.receiver.as_str(), m.name.as_str(), m.call))
            .collect();
        assert_eq!(
            accesses,
            [("self", "cards", false), ("self", "refresh", true)]
        );
        assert!(!facts.references.iter().any(|r| r.name == "cards"));
        assert_eq!(calls(&facts), [("refresh", 3, Some("reset"))]);
    }

    #[test]
    fn python_nested_definitions_restore_enclosing_caller() {
        let src = r#"class Server:
    def start(self, client: Client):
        def nested():
            client.connect()
        nested()
        return f"pretend() {status()}"
"#;
        let facts = parse("api.py", src.as_bytes()).unwrap();
        assert_eq!(
            calls(&facts),
            [
                ("connect", 4, Some("nested")),
                ("nested", 5, Some("start")),
                ("status", 6, Some("start"))
            ]
        );
        assert_eq!(
            facts
                .references
                .iter()
                .filter(|r| !r.call)
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["Client", "client"]
        );
    }

    #[test]
    fn go_method_receiver_and_type_references() {
        let src = b"package api\ntype Service struct{}\nfunc (s Service) Run(input *Message) {\n s.Send(input)\n}";
        let facts = parse("api.go", src).unwrap();
        assert_eq!(facts.definitions.len(), 2);
        assert_eq!(calls(&facts), [("Send", 4, Some("Run"))]);
        assert!(facts
            .references
            .iter()
            .any(|r| r.name == "Message" && !r.call));
    }

    #[test]
    fn js_arrows_and_typescript_methods() {
        let js = parse("index.mjs", b"const handle = x => service.open(x);").unwrap();
        assert_eq!(calls(&js), [("open", 1, Some("handle"))]);
        assert_eq!(js.references.len(), 3);
        let ts = parse("api.ts", b"class API { send(data: Data) { const body = build(data); return new Response(body); } }").unwrap();
        assert_eq!(
            calls(&ts),
            [("build", 1, Some("send")), ("Response", 1, Some("send"))]
        );
        assert!(ts.references.iter().any(|r| r.name == "Data" && !r.call));
    }

    #[test]
    fn callable_assignment_evaluates_its_receiver_in_the_enclosing_scope() {
        for (path, initializer) in [
            ("api.js", "(x => send(x))"),
            ("api.js", "x => send(x)"),
            ("api.ts", "((x => send(x)) as Handler)"),
        ] {
            let source = format!("getClient().connect = {initializer};");
            let facts = parse(path, source.as_bytes()).unwrap();
            assert_eq!(
                calls(&facts),
                [("getClient", 1, None), ("send", 1, Some("connect"))],
                "{source}"
            );
            assert!(facts.direct_calls().contains(&(1, 0)));
            assert!(!facts.references.iter().any(|r| r.name == "connect"));
            assert!(facts
                .definitions
                .iter()
                .any(|d| d.name == "connect" && d.callable));
        }
    }

    #[test]
    fn destructuring_writes_preserve_field_accesses() {
        for path in ["cart.js", "cart.ts"] {
            let src = b"class Cart {
                refresh() {
                    ({ total: this.total } = readTotals());
                    ({ price: this.price = 0 } = readPrice());
                    this.query = (x => load(x));
                }
            }";
            let facts = parse(path, src).unwrap();
            let members: Vec<_> = facts
                .members
                .iter()
                .map(|m| (m.receiver.as_str(), m.name.as_str(), m.call))
                .collect();
            assert_eq!(
                members,
                [("this", "total", false), ("this", "price", false)]
            );
            assert!(!facts
                .references
                .iter()
                .any(|r| matches!(r.name.as_str(), "total" | "price" | "query")));
            assert_eq!(
                calls(&facts),
                [
                    ("readTotals", 3, Some("refresh")),
                    ("readPrice", 4, Some("refresh")),
                    ("load", 5, Some("query")),
                ]
            );
        }
    }

    #[test]
    fn computed_binding_keys_keep_calls_without_recording_target_properties() {
        let source = b"function install() {
            getClient()[key()].connect = (x => send(x));
            client[select()] = (x => x);
            client.query = (x => x);
            const api = { [method()]: (x => x) };
            class Client { [field()] = (x => x); }
        }";
        let facts = parse("api.js", source).unwrap();
        assert_eq!(
            calls(&facts),
            [
                ("getClient", 2, Some("install")),
                ("key", 2, Some("install")),
                ("send", 2, Some("connect")),
                ("select", 3, Some("install")),
                ("method", 5, Some("install")),
                ("field", 6, Some("Client")),
            ]
        );
        assert!(facts
            .references
            .iter()
            .any(|r| r.name == "client" && r.line == 4));
        assert!(!facts
            .references
            .iter()
            .any(|r| matches!(r.name.as_str(), "connect" | "query" | "api")));
        assert!(!facts.members.iter().any(|m| m.name == "query"));
    }

    #[test]
    fn assigned_methods_are_definitions_not_calls() {
        let src = b"exports.render = data => build(data); const api = { refresh: () => update() };";
        let facts = parse("index.cjs", src).unwrap();
        assert_eq!(
            calls(&facts),
            [("build", 1, Some("render")), ("update", 1, Some("refresh"))]
        );
        assert_eq!(
            facts
                .references
                .iter()
                .filter(|r| !r.call)
                .map(|r| (r.name.as_str(), r.caller.as_deref()))
                .collect::<Vec<_>>(),
            [("exports", None), ("data", Some("render"))]
        );
    }

    #[test]
    fn jsx_counts_opening_tags_once() {
        assert_ne!(language("app.ts"), language("app.tsx"));
        for path in ["app.jsx", "app.tsx"] {
            let facts = parse(
                path,
                b"export const App = () => <UI.Frame><div><Menu items={load()} /></div></UI.Frame>;",
            )
            .unwrap();
            assert_eq!(
                calls(&facts),
                [
                    ("Frame", 1, Some("App")),
                    ("Menu", 1, Some("App")),
                    ("load", 1, Some("App"))
                ]
            );
            assert!(!facts
                .references
                .iter()
                .any(|r| r.name == "items" || r.name == "div"));
        }
    }

    #[test]
    fn skips_invalid_input_and_bounds_work() {
        assert!(parse("doc.md", b"hello").is_none());
        assert!(parse("api.rs", b"\0").is_none());
        assert!(parse("api.rs", b"\xff").is_none());
        assert!(parse("api.rs", &vec![b' '; MAX_BYTES + 1]).is_none());
        let nested = format!("{}target(){}", "(".repeat(500), ")".repeat(500));
        assert!(parse("app.js", nested.as_bytes())
            .unwrap()
            .references
            .is_empty());
        let facts = parse(
            "app.js",
            "function f(){a();b();c();d();e();}\n"
                .repeat(1200)
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(facts.definitions.len(), MAX_DEFINITIONS);
        assert_eq!(facts.references.len(), MAX_REFERENCES);
        let busy = format!("{}deliver()", "x;".repeat(MAX_REFERENCES));
        let facts = parse("app.js", busy.as_bytes()).unwrap();
        assert_eq!(calls(&facts), [("deliver", 1, None)]);
    }

    #[test]
    fn multiline_calls_stop_at_their_own_delimiter() {
        for (path, source, expected) in [
            (
                "view.tsx",
                "const item = <Widget\n  value={load(\n    n\n  )}\n/>;",
                vec![("Widget", 1, 5), ("load", 2, 4)],
            ),
            (
                "view.py",
                "value = api.fetch(\n  normalize(\n    arg),\n)\n",
                vec![("fetch", 1, 4), ("normalize", 2, 3)],
            ),
            (
                "view.rs",
                "fn draw(){ model.render(\n amount,\n); }",
                vec![("render", 1, 3)],
            ),
            (
                "view.go",
                "package app\nfunc draw(){ api.Render(\n amount,\n) }",
                vec![("Render", 2, 4)],
            ),
        ] {
            let facts = parse(path, source.as_bytes()).unwrap();
            let actual: Vec<_> = facts
                .references
                .iter()
                .filter(|r| r.call)
                .map(|r| (r.name.as_str(), r.line, r.end))
                .collect();
            assert_eq!(actual, expected, "{path}");
        }
    }

    #[test]
    fn contract_excerpts_exclude_method_and_qualified_calls() {
        for (path, code, expected) in [
            (
                "view.tsx",
                "draw(); x.draw(); <Widget/>; <ui.Widget />",
                vec!["draw", "Widget"],
            ),
            ("view.py", "convert(rows)\nrows.convert()", vec!["convert"]),
            (
                "view.go",
                "package app\nfunc main(){ Lock(); mu.Lock() }",
                vec!["Lock"],
            ),
            (
                "view.rs",
                "fn f(){ read_link(); std::fs::read_link(x); list.take(); }",
                vec!["read_link"],
            ),
        ] {
            let facts = parse(path, code.as_bytes()).unwrap();
            let direct: Vec<_> = facts
                .references
                .iter()
                .filter(|r| r.direct)
                .map(|r| r.name.as_str())
                .collect();
            assert_eq!(direct, expected, "{path}");
        }
    }
}
