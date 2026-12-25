//! Loads the contracts with `protoc` and validates them against the supported subset.

use super::list_files;
use anyhow::{bail, ensure, Context, Result};
use prost_build::Module;
use prost_reflect::{
    prost_types::FileDescriptorProto, DescriptorPool, DynamicMessage, ExtensionDescriptor,
    FieldDescriptor, FileDescriptor, Kind, MessageDescriptor, MethodDescriptor, Syntax,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    process::Command,
};

const VERBS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// Paths that the service itself serves over HTTP, in `crates/service/src/transport/http.rs`.
pub const PROBE_PATHS: [&str; 2] = ["/healthz", "/readyz"];

/// Methods of Tonic's generated clients. An RPC with one of these names would be defined twice or,
/// for `clone`, be ambiguous with `Clone::clone` on the clients and on `Arc`.
const TONIC_CLIENT_METHODS: [&str; 8] = [
    "new",
    "clone",
    "with_origin",
    "with_interceptor",
    "send_compressed",
    "accept_compressed",
    "max_decoding_message_size",
    "max_encoding_message_size",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// `proto/api`: served by this service.
    Incoming,
    /// `proto/external`: called by this service.
    Outgoing,
}

impl Side {
    pub fn dir(self) -> &'static str {
        match self {
            Side::Incoming => "api",
            Side::Outgoing => "external",
        }
    }
}

pub struct Contract {
    pub side: Side,
    pub file: FileDescriptor,
    /// Rust module name derived from the file name.
    pub module: String,
    /// Rust module path derived from the Protobuf package.
    pub package: Module,
    pub descriptor: FileDescriptorProto,
    /// HTTP bindings keyed by the full name of the method.
    pub bindings: HashMap<String, Vec<Binding>>,
    /// `#[serde(rename)]` attributes keyed by the path Prost uses for the field.
    pub renames: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct Binding {
    pub verb: &'static str,
    pub template: String,
    /// `template`, but with the parameter names of the first route of the same shape, because Axum
    /// requires routes that differ only by verb to use identical paths.
    pub route: String,
    pub path: Vec<Field>,
    pub query: Vec<Field>,
    pub body: Body,
}

#[derive(Clone)]
pub enum Body {
    None,
    Message,
    Field(Field),
}

#[derive(Clone)]
pub struct Field {
    pub name: String,
    pub json_name: String,
    /// Declared `optional`, so the Rust field is an `Option`.
    pub optional: bool,
}

impl Field {
    fn new(field: &FieldDescriptor) -> Self {
        Self {
            name: field.name().to_owned(),
            json_name: field.json_name().to_owned(),
            optional: is_optional(field),
        }
    }
}

/// The Rust identifier Prost uses for a Protobuf field, method, or module. Prost applies the same
/// conversion to all of them, but exposes it only through `Module`.
pub fn rust_name(name: &str) -> String {
    Module::from_protobuf_package_name(name)
        .parts()
        .collect::<String>()
}

/// Compile the contracts without validating them. Returns the name of each contract file with the
/// descriptors of all files.
pub fn descriptors(proto_dir: &Path) -> Result<(Vec<(Side, String)>, DescriptorPool)> {
    let mut names = Vec::new();
    for side in [Side::Incoming, Side::Outgoing] {
        for path in list_files(&proto_dir.join(side.dir()))? {
            let path = path.to_str().context("contract file names must be UTF-8")?;
            if !path.ends_with(".proto") {
                continue;
            }
            let name = format!("{}/{path}", side.dir());
            ensure!(
                !path.contains('/'),
                "proto/{name}: contracts must be placed directly in proto/{}",
                side.dir()
            );
            names.push((side, name));
        }
    }
    if names.is_empty() {
        // `protoc` does not accept an empty list. A service may have no contracts yet.
        ensure!(proto_dir.is_dir(), "{} is missing", proto_dir.display());
        return Ok((names, DescriptorPool::global()));
    }
    let pool = compile(proto_dir, names.iter().map(|(_, name)| name.as_str()))?;
    Ok((names, pool))
}

pub fn load(proto_dir: &Path) -> Result<Vec<Contract>> {
    let (names, pool) = descriptors(proto_dir)?;
    let mut validator = Validator {
        http: pool.get_extension_by_name("google.api.http"),
        contracts: names.iter().map(|(_, name)| name.clone()).collect(),
        incoming_routes: Routes::default(),
        reported: HashSet::new(),
        errors: Vec::new(),
    };
    let mut contracts = Vec::new();
    for (side, name) in &names {
        let file = pool
            .get_file_by_name(name)
            .with_context(|| format!("protoc returned no descriptor for {name}"))?;
        contracts.push(validator.contract(*side, &file));
    }
    validator.unique_modules(&contracts);
    validator.finish()?;
    Ok(contracts)
}

fn compile<'a>(proto_dir: &Path, names: impl Iterator<Item = &'a str>) -> Result<DescriptorPool> {
    let descriptors = tempfile::NamedTempFile::new()?;
    let protoc = std::env::var_os("PROTOC").unwrap_or_else(|| "protoc".into());
    let output = Command::new(&protoc)
        .current_dir(proto_dir)
        .args(["--proto_path=.", "--proto_path=vendor", "--include_imports"])
        .arg("--descriptor_set_out")
        .arg(descriptors.path())
        .args(names)
        .output()
        .with_context(|| format!("running {}; is protoc installed?", protoc.to_string_lossy()))?;
    if !output.status.success() {
        bail!(
            "protoc rejected the contracts:\n{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    let bytes = std::fs::read(descriptors.path())?;
    // The global pool already holds the `google/protobuf` files, and files already present are kept.
    // That matters because each protoc release bundles its own versions, which would show up as drift
    // in the generated descriptor set.
    let mut pool = DescriptorPool::global();
    pool.decode_file_descriptor_set(bytes.as_slice())
        .context("reading protoc output")?;
    Ok(pool)
}

/// Routes already claimed on one server.
#[derive(Default)]
struct Routes {
    /// Verb and path shape to the method that claimed it.
    owners: HashMap<(&'static str, String), String>,
    /// Path shape to the first template that used it.
    templates: HashMap<String, String>,
}

struct Validator {
    http: Option<ExtensionDescriptor>,
    contracts: BTreeSet<String>,
    incoming_routes: Routes,
    /// Fields already reported as having an unsupported type.
    reported: HashSet<String>,
    errors: Vec<String>,
}

impl Validator {
    fn finish(self) -> Result<()> {
        ensure!(
            self.errors.is_empty(),
            "unsupported contracts:\n  {}",
            self.errors.join("\n  ")
        );
        Ok(())
    }

    fn unique_modules(&mut self, contracts: &[Contract]) {
        let mut packages = HashMap::new();
        let mut modules = HashMap::new();
        for contract in contracts {
            let name = contract.descriptor.name();
            if let Some(other) = packages.insert(&contract.package, name) {
                self.errors.push(format!(
                    "proto/{name}: package `{}` is already defined by proto/{other}; use one package per file",
                    contract.descriptor.package()
                ));
            }
            if let Some(other) = modules.insert((contract.side.dir(), &contract.module), name) {
                self.errors.push(format!(
                    "proto/{name}: generates the same Rust module as proto/{other}; rename one file"
                ));
            }
        }
    }

    fn contract(&mut self, side: Side, file: &FileDescriptor) -> Contract {
        let name = file.name();
        if file.syntax() != Syntax::Proto3 {
            self.errors
                .push(format!("proto/{name}: only proto3 is supported"));
        }
        if file.package_name().is_empty() {
            self.errors
                .push(format!("proto/{name}: a `package` declaration is required"));
        }

        let mut bindings = HashMap::new();
        for service in file.services() {
            let mut outgoing_routes = Routes::default();
            let mut rust_methods = HashMap::new();
            for method in service.methods() {
                let rust_method = rust_name(method.name());
                if let Some(other) = rust_methods.get(&rust_method) {
                    self.errors.push(format!(
                        "proto/{name}: {}.{}: generates the same Rust method `{rust_method}` as `{other}`; rename one RPC",
                        service.full_name(),
                        method.name()
                    ));
                } else {
                    rust_methods.insert(rust_method, method.name().to_owned());
                }
                let result = self.method(side, &method).and_then(|rules| {
                    let routes = match side {
                        Side::Incoming => &mut self.incoming_routes,
                        Side::Outgoing => &mut outgoing_routes,
                    };
                    rules
                        .iter()
                        .map(|rule| binding(side, &method, rule, routes))
                        .collect::<Result<Vec<_>>>()
                });
                match result {
                    Ok(rules) => {
                        bindings.insert(method.full_name().to_owned(), rules);
                    }
                    Err(error) => self.errors.push(format!(
                        "proto/{name}: {}.{}: {error}",
                        service.full_name(),
                        method.name()
                    )),
                }
            }
        }

        let mut renames = BTreeMap::new();
        for message in file.messages() {
            self.message(&message, &mut renames);
        }

        let stem = name
            .rsplit('/')
            .next()
            .and_then(|file| file.strip_suffix(".proto"))
            .unwrap_or(name);
        Contract {
            side,
            file: file.clone(),
            module: rust_name(stem),
            package: Module::from_protobuf_package_name(file.package_name()),
            descriptor: file.file_descriptor_proto().clone(),
            bindings,
            renames,
        }
    }

    /// Check a method and return its `google.api.http` rules, primary binding first.
    fn method(&mut self, side: Side, method: &MethodDescriptor) -> Result<Vec<DynamicMessage>> {
        ensure!(
            !method.is_client_streaming() && !method.is_server_streaming(),
            "streaming RPCs are not supported"
        );
        ensure!(
            !TONIC_CLIENT_METHODS.contains(&rust_name(method.name()).as_str()),
            "the name conflicts with a method that the generated code uses; rename the RPC"
        );
        let mut visited = HashSet::new();
        for (role, message) in [("request", method.input()), ("response", method.output())] {
            if let Some(problem) =
                self.unsupported_type(message.full_name(), &message.parent_file())
            {
                bail!("{role} type {problem}");
            }
            self.message_types(&message, &mut visited)?;
        }

        let options = method.options();
        let rule = match &self.http {
            Some(http) if options.has_extension(http) => options
                .get_extension(http)
                .as_message()
                .context("google.api.http is not a message")?
                .clone(),
            _ => {
                ensure!(
                    side == Side::Incoming,
                    "a google.api.http binding is required, because the generated client supports both transports"
                );
                return Ok(Vec::new());
            }
        };
        let additional = rule
            .get_field_by_name("additional_bindings")
            .and_then(|value| value.as_list().map(<[_]>::to_vec))
            .unwrap_or_default();
        let mut rules = vec![rule];
        for value in &additional {
            let rule = value
                .as_message()
                .context("additional_bindings is not a message")?;
            ensure!(
                !rule.has_field_by_name("additional_bindings"),
                "additional_bindings cannot be nested"
            );
            rules.push(rule.clone());
        }
        Ok(rules)
    }

    /// Check the types of all fields reachable from `message`.
    fn message_types(
        &mut self,
        message: &MessageDescriptor,
        visited: &mut HashSet<String>,
    ) -> Result<()> {
        if !visited.insert(message.full_name().to_owned()) {
            return Ok(());
        }
        for field in message.fields() {
            if let Some(problem) = self.field_type(&field) {
                bail!("field {problem}");
            }
            if let Kind::Message(nested) = field.kind() {
                self.message_types(&nested, visited)?;
            }
        }
        Ok(())
    }

    fn field_type(&mut self, field: &FieldDescriptor) -> Option<String> {
        let kind = match field.kind() {
            // The entry message is synthesized by protoc; the declared type is that of its value.
            Kind::Message(entry) if field.is_map() => entry.map_entry_value_field().kind(),
            kind => kind,
        };
        let problem = match kind {
            Kind::Message(message) => {
                self.unsupported_type(message.full_name(), &message.parent_file())
            }
            Kind::Enum(kind) => self.unsupported_type(kind.full_name(), &kind.parent_file()),
            _ => None,
        }?;
        self.reported.insert(field.full_name().to_owned());
        Some(format!("`{}` has type {problem}", field.full_name()))
    }

    fn unsupported_type(&self, name: &str, file: &FileDescriptor) -> Option<String> {
        if name.starts_with("google.protobuf.") {
            Some(format!(
                "`{name}`; google.protobuf well-known types are not supported"
            ))
        } else if !self.contracts.contains(file.name()) {
            Some(format!(
                "`{name}` from {}, which is outside proto/api and proto/external",
                file.name()
            ))
        } else {
            None
        }
    }

    /// Check a message that may be unused by any method, and collect its field renames.
    fn message(&mut self, message: &MessageDescriptor, renames: &mut BTreeMap<String, String>) {
        for field in message.fields() {
            if !self.reported.contains(field.full_name()) {
                if let Some(problem) = self.field_type(&field) {
                    let file = message.parent_file();
                    self.errors
                        .push(format!("proto/{}: field {problem}", file.name()));
                }
            }
            let oneof = field.containing_oneof().filter(|_| !is_optional(&field));
            let (path, derived) = match oneof {
                Some(oneof) => (
                    format!(".{}.{}", oneof.full_name(), field.name()),
                    serde_variant_name(field.name()),
                ),
                None => (
                    format!(".{}", field.full_name()),
                    serde_field_name(field.name()),
                ),
            };
            if derived != field.json_name() {
                renames.insert(path, format!("#[serde(rename = {:?})]", field.json_name()));
            }
        }
        for nested in message.child_messages() {
            if !nested.is_map_entry() {
                self.message(&nested, renames);
            }
        }
    }
}

fn binding(
    side: Side,
    method: &MethodDescriptor,
    rule: &DynamicMessage,
    routes: &mut Routes,
) -> Result<Binding> {
    let text = |name: &str| {
        rule.get_field_by_name(name)
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    ensure!(
        !rule.has_field_by_name("custom"),
        "`custom` HTTP verbs are not supported"
    );
    ensure!(
        text("response_body").is_empty(),
        "`response_body` is not supported"
    );
    let verb = VERBS
        .into_iter()
        .find(|verb| rule.has_field_by_name(verb))
        .context("the HTTP binding has no verb")?;
    let template = text(verb);
    let input = method.input();

    let mut shape = String::new();
    let mut path: Vec<FieldDescriptor> = Vec::new();
    let segments = template
        .strip_prefix('/')
        .with_context(|| format!("path `{template}` must start with `/`"))?;
    for segment in segments.split('/') {
        shape.push('/');
        match path_parameter(&template, segment)? {
            Some(name) => {
                let field = path_field(&input, &template, name)?;
                ensure!(
                    !path.contains(&field),
                    "path `{template}` uses field `{name}` twice"
                );
                path.push(field);
                shape.push_str("{}");
            }
            None => shape.push_str(segment),
        }
    }

    ensure!(
        side == Side::Outgoing || !PROBE_PATHS.contains(&template.as_str()),
        "path `{template}` is reserved for the probes of this service"
    );

    let body_name = text("body");
    let (body, body_field) = match body_name.as_str() {
        "" => (Body::None, None),
        "*" => (Body::Message, None),
        name => {
            let field = input.get_field_by_name(name).with_context(|| {
                format!("`body` names `{name}`, which is not a field of the request message")
            })?;
            ensure!(
                matches!(field.kind(), Kind::Message(_))
                    && !field.is_list()
                    && !field.is_map()
                    && field.containing_oneof().is_none_or(|_| is_optional(&field)),
                "`body` names `{name}`, which is not a singular message field"
            );
            (Body::Field(Field::new(&field)), Some(field))
        }
    };

    let mut query = Vec::new();
    if !matches!(body, Body::Message) {
        for field in input.fields() {
            if path.contains(&field) || body_field.as_ref() == Some(&field) {
                continue;
            }
            ensure!(
                is_scalar(&field) && field.kind() != Kind::Bytes,
                "field `{}` is bound to neither path nor body, and only singular string, number, and bool fields can be query parameters",
                field.name()
            );
            query.push(Field::new(&field));
        }
    }

    // Claimed last, so that an invalid binding does not cause misleading conflicts.
    if let Some(owner) = routes
        .owners
        .insert((verb, shape.clone()), method.full_name().to_owned())
    {
        bail!(
            "duplicate route `{} {template}`, already bound by {owner}",
            verb.to_uppercase()
        );
    }
    let route = routes
        .templates
        .entry(shape)
        .or_insert_with(|| template.clone())
        .clone();
    Ok(Binding {
        verb,
        template,
        route,
        path: path.iter().map(Field::new).collect(),
        query,
        body,
    })
}

/// Return the field named by a `{field}` segment, or `None` for a literal segment.
fn path_parameter<'a>(template: &str, segment: &'a str) -> Result<Option<&'a str>> {
    if let Some(name) = segment
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Ok(Some(name));
        }
    }
    ensure!(
        !segment.contains(['*', '{', '}', '=']),
        "path `{template}` is not supported: wildcards and nested templates cannot be used, and each parameter must be a whole `{{field}}` segment"
    );
    let literal = segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~:".contains(&b));
    ensure!(
        literal && !segment.starts_with(':') && !matches!(segment, "" | "." | ".."),
        "path `{template}` has the invalid segment `{segment}`"
    );
    Ok(None)
}

fn path_field(input: &MessageDescriptor, template: &str, name: &str) -> Result<FieldDescriptor> {
    let field = input.get_field_by_name(name).with_context(|| {
        format!("path `{template}` names `{name}`, which is not a field of the request message")
    })?;
    ensure!(
        is_scalar(&field) && !matches!(field.kind(), Kind::Bytes | Kind::Float | Kind::Double),
        "path `{template}` names `{name}`, which is not a singular string, integer, or bool field"
    );
    Ok(field)
}

/// Whether Prost represents the field as a plain scalar, possibly in an `Option`.
fn is_scalar(field: &FieldDescriptor) -> bool {
    !field.is_list()
        && !matches!(field.kind(), Kind::Message(_) | Kind::Enum(_))
        && field.containing_oneof().is_none_or(|_| is_optional(field))
}

fn is_optional(field: &FieldDescriptor) -> bool {
    field.field_descriptor_proto().proto3_optional()
}

/// The name `#[serde(rename_all = "camelCase")]` derives for a struct field.
fn serde_field_name(proto_name: &str) -> String {
    let rust_name = rust_name(proto_name);
    let mut name = String::new();
    for word in rust_name.trim_start_matches("r#").split('_') {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            name.push(first.to_ascii_uppercase());
            name.push_str(chars.as_str());
        }
    }
    lower_first(&name)
}

/// The name `#[serde(rename_all = "camelCase")]` derives for a oneof variant.
fn serde_variant_name(proto_name: &str) -> String {
    let mut name = heck::ToUpperCamelCase::to_upper_camel_case(proto_name);
    if name == "Self" {
        name.push('_');
    }
    lower_first(&name)
}

fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_ascii_lowercase().to_string() + chars.as_str()
    })
}
