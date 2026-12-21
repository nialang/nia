// SPDX-License-Identifier: GPL-3.0-or-later
//! Generate the typed call boundary for native Nia libraries.
use super::Binding;
use nia_package_metadata::library::{Export, Library, Lifecycle, Value, query};
use std::fmt::Write;

const COMMON: &str = include_str!("query_common.nia");
const PROVIDER: &str = include_str!("query_provider.nia");
const CLIENT: &str = include_str!("query_client.nia");

fn diagnostic_support(code: &mut String) {
    writeln!(
        code,
        r#"
const nia_query_max_visits: u64 = {};
const nia_query_diagnostic_size: usize = {};
const nia_query_diagnostic_words: usize = {};
const nia_query_epoch_text = b"{}";
"#,
        query::MAX_DEPENDENCY_VISITS,
        query::DIAGNOSTIC_SIZE,
        query::DIAGNOSTIC_SIZE / 8,
        nia_compat::PROTOCOL_EPOCH,
    )
    .unwrap();
    code.push_str(include_str!("query_diagnostic.nia"));
}

fn pointer(export: &Export) -> String {
    let types = export
        .parameters
        .iter()
        .map(Value::spelling)
        .collect::<Vec<_>>()
        .join(", ");
    format!("&fun({types}) {}", export.result.spelling())
}

fn literal(bytes: &[u8]) -> String {
    let mut result = String::from("b\"");
    for &byte in bytes {
        match byte {
            b' '..=b'~' if !matches!(byte, b'"' | b'\\') => result.push(char::from(byte)),
            _ => write!(result, "\\x{byte:02x}").unwrap(),
        }
    }
    result.push('"');
    result
}

pub(super) struct Bootstrap<'a> {
    pub dependencies: &'a [DependencyCheck],
    pub hooks: Option<&'a Lifecycle>,
}

pub(super) fn provider(library: &Library, bootstrap: Bootstrap<'_>) -> Result<String, String> {
    let mut code = String::from("using niaProvider;\n");
    for name in library.interface.records()?.keys() {
        writeln!(code, "using niaProvider::{{{name}}};").unwrap();
    }
    if let Some(probe) = library.image_stack_probe() {
        // An unused import does not select the module. A bare entry static
        // roots the exact definition without calling its special native ABI.
        writeln!(code, "using nia_query_stack_probe;").unwrap();
        writeln!(
            code,
            "static nia_query_probe: &extern fun() () = &nia_query_stack_probe::{};",
            probe.symbol()
        )
        .unwrap();
    }
    writeln!(
        code,
        r#"
const nia_query_magic = {};
const nia_query_domain = {};
const nia_query_epoch: u32 = {};
const nia_query_domain_kind: u32 = {};
const nia_query_callable_kind: u32 = {};
const nia_query_effect_bytes: usize = {};
const nia_query_header_size: usize = {};
const nia_query_record_header_size: usize = {};
const nia_query_max_slots: usize = {};
const nia_query_max_request_size: usize = {};
const nia_query_check_dependency: u64 = {};
const nia_query_collector: u64 = {};
const nia_query_max_depth: u64 = {};
const nia_query_diagnose: u64 = {};
"#,
        literal(query::MAGIC),
        literal(&query::domain(library)),
        nia_compat::PROTOCOL_EPOCH,
        query::DOMAIN,
        query::CALLABLE,
        query::EFFECT_MASK_BYTES,
        query::HEADER_SIZE,
        query::RECORD_HEADER_SIZE,
        query::MAX_SLOTS,
        query::MAX_REQUEST_SIZE,
        query::CHECK_DEPENDENCY,
        query::COLLECTOR,
        query::MAX_DEPENDENCY_DEPTH,
        query::DIAGNOSE,
    )
    .unwrap();
    code.push_str(COMMON);
    diagnostic_support(&mut code);
    code.push_str(&PROVIDER.replace("nia_query_symbol", &library.symbol()));
    dependency_checks(&mut code, bootstrap.dependencies);
    collector(&mut code, library, bootstrap);
    code.push_str(
        "\nfun nia_query_find_entry(payload: usize, size: usize) (u32, usize, usize) {\n",
    );
    for (index, export) in library.interface.exports.iter().enumerate() {
        let prefix = query::callable_prefix(export);
        let name = query::callable_name(export);
        let contract = &prefix[name.len()..];
        let effects = query::effect_masks(export)?;
        let payload_size = prefix.len() + query::EFFECT_MASK_BYTES;
        let effect_arguments = effects
            .iter()
            .map(|mask| format!("0x{mask:016x}u64"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            code,
            r#"    if size >= {} and nia_query_matches(payload, &{}[0], {}) {{
        if size < {} or not nia_query_matches(payload + {}, &{}[0], {}) {{
            return (nia_query_entry_contract, 0, 0);
        }}
        if size != {} {{ return (nia_query_entry_malformed, 0, 0); }}
        let effects = payload + {};
        let effectResult = nia_query_effects_compare(effects, {}, {});
        if effectResult == nia_query_effects_incompatible {{ return (nia_query_entry_effects, 0, 0); }}
        if effectResult != nia_query_effects_match {{ return (nia_query_entry_malformed, 0, 0); }}
        let entry: {} = &niaProvider::{};
        return (nia_query_entry_found, {}, entry as usize);
    }}"#,
            name.len(),
            literal(&name),
            name.len(),
            prefix.len(),
            name.len(),
            literal(contract),
            contract.len(),
            payload_size,
            prefix.len(),
            export.parameters.len(),
            effect_arguments,
            pointer(export),
            export.name,
            index + 1,
        )
        .unwrap();
    }
    code.push_str("    (nia_query_entry_missing, 0, 0)\n}\n");
    Ok(code)
}

pub(super) struct DependencyCheck {
    pub symbol: String,
    pub request: Vec<u8>,
    pub diagnostic: Vec<u8>,
    pub collector: Option<Vec<u8>>,
}

fn collector(code: &mut String, library: &Library, bootstrap: Bootstrap<'_>) {
    if !library.requires_activation() {
        code.push_str("\nfun nia_query_collector_address() usize { 0 }\n");
        return;
    }
    code.push_str(
        r#"
fun nia_query_collector_address() usize { &nia_query_collect as usize }
fun nia_query_collect(plan: &mut std::plugin::lifecycle::Plan) bool {
"#,
    );
    for (index, dep) in bootstrap.dependencies.iter().enumerate() {
        if let Some(request) = &dep.collector {
            writeln!(code, r#"    let child{index} = std::plugin::lifecycle::lookup(&{}, &{});
    if child{index} == 0 or not plan.visit((&child{index} as &std::plugin::lifecycle::Collect).*) {{ return false; }}"#, dep.symbol, literal(request)).unwrap();
        }
    }
    if let Some(hooks) = bootstrap.hooks {
        writeln!(
            code,
            r#"    plan.add(&mut nia_query_phase, &nia_query_initialize, &niaProvider::{})
}}
static mut nia_query_phase: usize = 0;
fun nia_query_initialize() std::plugin::LoadError!() {{
    if not niaProvider::{}() {{ return std::plugin::initializationFailed({})!; }}
    !()
}}"#,
            hooks.shutdown,
            hooks.init,
            literal(library.identity().as_bytes())
        )
        .unwrap();
    } else {
        code.push_str("    true\n}\n");
    }
}

fn dependency_checks(code: &mut String, dependencies: &[DependencyCheck]) {
    for dependency in dependencies {
        writeln!(code, "extern fun {}(request: usize, length: usize, response: usize, capacity: usize, written: usize) u32;", dependency.symbol).unwrap();
    }
    diagnostic_checks(code, dependencies);
    code.push_str("\nfun nia_query_check_children(depth: u64, visits: u64) u64 {\n");
    if dependencies.is_empty() {
        code.push_str("    _ = depth;\n    visits\n}\n");
        return;
    }
    code.push_str("    let mut remaining = visits;\n");
    for dependency in dependencies {
        writeln!(
            code,
            r#"    remaining = nia_query_check_child(&{}, &{}[0], {}, depth, remaining);
    if remaining == u64::MAX {{ return u64::MAX; }}"#,
            dependency.symbol,
            literal(&dependency.request),
            dependency.request.len()
        )
        .unwrap();
    }
    code.push_str("    remaining\n}\n");
}

fn diagnostic_checks(code: &mut String, dependencies: &[DependencyCheck]) {
    if !dependencies.is_empty() {
        code.push_str(include_str!("query_dependency.nia"));
    }
    code.push_str("\nfun nia_query_diagnose_children(depth: u64, visits: u64, output: usize) (u64, usize) {\n");
    if dependencies.is_empty() {
        code.push_str("    _ = depth;\n    _ = output;\n    (visits, 0)\n}\n");
        return;
    }
    code.push_str("    let mut result: (u64, usize) = (visits, 0);\n");
    for dependency in dependencies {
        writeln!(
            code,
            r#"    result = nia_query_diagnose_child(&{}, &{}[0], {}, depth, result.0, output);
    if result.0 == u64::MAX or result.1 != 0 {{ return result; }}"#,
            dependency.symbol,
            literal(&dependency.diagnostic),
            dependency.diagnostic.len()
        )
        .unwrap();
    }
    code.push_str("    result\n}\n");
}

fn reply(
    code: &mut String,
    library: &Library,
    exports: &[Export],
    callee: &str,
) -> Result<(String, usize), String> {
    let request = query::Query::new(library, exports)?;
    let word = (library.target.pointer_width() / 8) as usize;
    let words = request.reply_size().div_ceil(word);
    let prefix = request.reply_prefix();
    writeln!(
        code,
        "    let mut response: [usize; {words}] = [0; {words}];"
    )
    .unwrap();
    let call = format!(
        "nia_query_read_reply({}, &{}[0], {}, &{}[0], {}, &mut response[0] as usize, {}, {})",
        callee,
        literal(request.request()),
        request.request().len(),
        literal(prefix),
        prefix.len(),
        request.reply_size(),
        exports.len(),
    );
    Ok((call, prefix.len() / word))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Consumer {
    Client,
    Provider,
}

fn activation(
    code: &mut String,
    library: &Library,
    binding: Binding,
    query: &str,
) -> Result<(), String> {
    if library.requires_activation() {
        let request = query::Query::collector_request(library)?;
        writeln!(
            code,
            "    let collector = std::plugin::lifecycle::lookup({query}, &{});",
            literal(&request)
        )
        .unwrap();
        let activate =
            "std::plugin::lifecycle::activate((&collector as &std::plugin::lifecycle::Collect).*)";
        match binding {
            Binding::Plugin => {
                code.push_str("    if not std::plugin::ownsSlots(query, &[collector]) { return .Incompatible!; }\n");
                writeln!(code, "    {activate}.?;").unwrap();
            }
            Binding::Linked => {
                code.push_str("    if collector == 0 { return 0; }\n");
                writeln!(
                    code,
                    "    match {activate} {{ !_ => {{}}, _ => return 0, }}"
                )
                .unwrap();
            }
        }
    }
    Ok(())
}

pub(super) fn bindings(
    library: &Library,
    binding: Binding,
    consumer: Consumer,
) -> Result<String, String> {
    let mut code = String::new();
    for template in &library.interface.templates {
        if binding == Binding::Plugin && template.name.as_deref() == Some("load") {
            return Err("plugin binding reserves the name `load`".into());
        }
    }
    code.push_str(&nia_package_metadata::library::template::bindings(
        &library.interface.templates,
        &library.interface.traits,
        &library.interface.nominals,
        library.target,
    )?);
    if library.interface.exports.is_empty() {
        return Ok(code);
    }
    let symbol = library.symbol();
    let linked_query = format!("&{symbol}");
    if binding == Binding::Linked {
        writeln!(code,
            "extern fun {symbol}(request: usize, length: usize, response: usize, capacity: usize, written: usize) u32;"
        ).unwrap();
    }
    writeln!(
        code,
        "const nia_query_header_size: usize = {};",
        query::HEADER_SIZE
    )
    .unwrap();
    code.push_str(COMMON);
    code.push_str(CLIENT);
    for declaration in library.interface.records()?.values() {
        writeln!(code, "pub {declaration}").unwrap();
    }
    if binding == Binding::Plugin {
        plugin(&mut code, library)?;
    }
    for (index, export) in library.interface.exports.iter().enumerate() {
        let args = (0..export.parameters.len())
            .map(|i| format!("arg{i}"))
            .collect::<Vec<_>>();
        let params = args
            .iter()
            .zip(&export.parameters)
            .map(|(name, ty)| format!("{name}: {}", ty.spelling()))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            code,
            "pub fun {}({params}) {} {{",
            export.name,
            export.result.spelling()
        )
        .unwrap();
        match binding {
            Binding::Plugin => writeln!(code, "    if not isCompatible() {{ std::builtin::trap(); }}\n    let slot = nia_query_slots[{index}];").unwrap(),
            Binding::Linked => writeln!(code, r#"    let mut slot = std::builtin::atomicLoad[usize](nia_query_slot{index}, std::atomic::Acquire);
    if slot == 0 {{
        slot = nia_query_bind{index}();
        if slot == 0 {{ std::builtin::trap(); }}
        std::builtin::atomicStore[usize](nia_query_slot{index}, slot, std::atomic::Release);
    }}"#).unwrap(),
        }
        writeln!(
            code,
            "    let ptr = &slot as &{};\n    (ptr.*)({})\n}}",
            pointer(export),
            args.join(", ")
        )
        .unwrap();
        if binding == Binding::Linked {
            writeln!(
                code,
                "static mut nia_query_slot{index}: usize = 0;\nfun nia_query_bind{index}() usize {{"
            )
            .unwrap();
            let (call, slot) = reply(
                &mut code,
                library,
                std::slice::from_ref(export),
                &linked_query,
            )?;
            writeln!(code, "    if {call} != 0 {{ return 0; }}").unwrap();
            // Provider calls are covered by the outer activation plan, including
            // calls from hooks to dependencies reserved by that same attempt.
            if consumer == Consumer::Client {
                activation(&mut code, library, binding, &linked_query)?;
            }
            writeln!(code, "    response[{slot}]\n}}").unwrap();
        }
    }
    if binding == Binding::Linked {
        code.push_str("pub fun isCompatible() bool {\n");
        let (call, _) = reply(
            &mut code,
            library,
            &library.interface.exports,
            &linked_query,
        )?;
        writeln!(code, "    {call} == 0\n}}").unwrap();
    }
    Ok(code)
}

fn plugin(code: &mut String, library: &Library) -> Result<(), String> {
    let exports = &library.interface.exports;
    if exports.iter().any(|export| export.name == "load")
        || library.interface.records()?.contains_key("load")
    {
        return Err("plugin binding reserves the name `load`".into());
    }
    diagnostic_support(code);
    let request = query::Query::diagnostic_request(library, &[])?;
    writeln!(
        code,
        "const nia_query_diagnostic_request = {};",
        literal(&request)
    )
    .unwrap();
    code.push_str(include_str!("query_plugin.nia"));
    plugin_rejection(code, library);
    plugin_installer(code, library)
}

fn plugin_rejection(code: &mut String, library: &Library) {
    let exports = &library.interface.exports;
    code.push_str(
        r#"
fun nia_query_rejection(query: std::plugin::Query, status: u32) std::plugin::LoadError {
    if status == 3 { return nia_query_dependency_error(query); }
    let reason = status & 255;
    let ordinal = status >> nia_query_ordinal_shift;
"#,
    );
    writeln!(
        code,
        "    let library = {};",
        literal(library.identity().as_bytes())
    )
    .unwrap();
    code.push_str("    match ordinal {\n");
    for (index, export) in exports.iter().enumerate() {
        writeln!(
            code,
            "        {} => nia_query_mismatch(library, {}, reason),",
            index + 1,
            literal(export.name.as_bytes())
        )
        .unwrap();
    }
    code.push_str("        _ => .Incompatible,\n    }\n}\n");
}

fn plugin_installer(code: &mut String, library: &Library) -> Result<(), String> {
    let exports = &library.interface.exports;
    let count = exports.len();
    let symbol = library.symbol();
    writeln!(
        code,
        r#"
static mut nia_query_binding: std::plugin::Binding = std::plugin::unbound;
static mut nia_query_slots: [usize; {count}] = [0; {count}];
pub fun isCompatible() bool {{
    nia_query_binding.isLoaded()
}}
pub fun load(path: &[u8]) std::plugin::LoadError!() {{
    nia_query_binding.load(path, b"{symbol}\x00", &nia_query_install)
}}
fun nia_query_install(query: std::plugin::Query) std::plugin::LoadError!() {{
"#
    )
    .unwrap();
    let (call, first) = reply(code, library, exports, "query")?;
    writeln!(
        code,
        r#"    let status = {call};
    if status != 0 {{ return nia_query_rejection(query, status)!; }}
    if not std::plugin::ownsSlots(query, &response[{first}..]) {{ return .Incompatible!; }}"#
    )
    .unwrap();
    activation(code, library, Binding::Plugin, "query")?;
    writeln!(
        code,
        r#"    let mut index: usize = 0;
    while index < {count} {{
        nia_query_slots[index] = response[{first} + index];
        index += 1;
    }}
    !()
}}"#
    )
    .unwrap();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CLIENT;

    #[test]
    fn client_query_validates_response_shape_before_slots() {
        assert!(CLIENT.contains("responseSize < nia_query_header_size"));
        assert!(CLIENT.contains("responseSize - prefixSize != slotCount * word"));
        assert!(CLIENT.contains("nia_query_read_little(response + 32, 8)"));
    }
}
