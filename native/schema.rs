use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::atomic::{AtomicBool, Ordering},
};

use graphql_parser::schema as ast;
use serde_json::Value;

use crate::{
    http,
    model::{Request, Response},
};

const QUERY: &str = r#"
query InsomniumIntrospection {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    directives {
      name description locations
      args { ...InputDetails }
    }
    types {
      kind name description
      fields(includeDeprecated: true) {
        name description isDeprecated deprecationReason
        args { ...InputDetails }
        type { ...TypeReference }
      }
      inputFields { ...InputDetails }
      interfaces { name }
      possibleTypes { name }
      enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
    }
  }
}
fragment InputDetails on __InputValue {
  name description defaultValue
  type { ...TypeReference }
}
"#;

const SCHEMA_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub struct Cache(std::collections::VecDeque<(String, u64, Schema)>);

impl Cache {
    pub fn insert(&mut self, owner: &str, identity: u64, text: &str) -> Result<(), String> {
        let schema = load(text)?;
        self.remove(owner);
        self.0.push_front((owner.into(), identity, schema));
        self.0.truncate(4);
        Ok(())
    }
    pub fn get(&self, owner: &str, identity: u64) -> Option<&Schema> {
        self.0
            .iter()
            .find(|(id, key, _)| id == owner && *key == identity)
            .map(|(_, _, schema)| schema)
    }
    pub fn remove(&mut self, owner: &str) {
        self.0.retain(|(id, _, _)| id != owner)
    }
}

pub fn inspect_with_settings(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    signing: &str,
) -> Result<Response, String> {
    inspect(request, cancel, settings, signing, false)
}

pub fn inspect_with_metadata(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    signing: &str,
) -> Result<Response, String> {
    inspect(request, cancel, settings, signing, true)
}

fn inspect(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    signing: &str,
    metadata: bool,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    let mut introspection = request.clone();
    introspection.method = "POST".into();
    introspection.kind = "GraphQL".into();
    introspection.body_mode = "graphql".into();
    let mut reference = "kind name".to_string();
    for _ in 0..12 {
        reference = format!("kind name ofType {{ {reference} }}");
    }
    let query = if metadata {
        std::borrow::Cow::Owned(
            QUERY
                .replacen("kind name description", "kind name description isOneOf", 1)
                .replacen(
                    "name description locations",
                    "name description locations isRepeatable",
                    1,
                )
                .replace(
                    "args { ...InputDetails }",
                    "args(includeDeprecated: true) { ...InputDetails }",
                ),
        )
    } else {
        std::borrow::Cow::Borrowed(QUERY)
    };
    introspection.body = format!("{query}\nfragment TypeReference on __Type {{ {reference} }}");
    introspection.headers = introspection
        .headers
        .lines()
        .filter(|line| {
            !line.split_once(':').is_some_and(|(name, _)| {
                [
                    "content-type",
                    "content-length",
                    "content-encoding",
                    "transfer-encoding",
                ]
                .iter()
                .any(|header| name.trim().eq_ignore_ascii_case(header))
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut response = http::send_with_client(
        &introspection,
        cancel,
        settings,
        http::SendMode::Schema,
        signing,
    )?;
    if response.body.len() > SCHEMA_LIMIT {
        return Err("GraphQL introspection exceeds 4 MiB".into());
    }
    if !response.status.starts_with('2') {
        return Err(format!(
            "GraphQL introspection returned HTTP {}",
            response.status
        ));
    }
    check_cancel(cancel)?;
    let payload: Value = serde_json::from_str(&response.body)
        .map_err(|error| format!("Invalid GraphQL introspection response: {error}"))?;
    if let Some(errors) = payload["errors"]
        .as_array()
        .filter(|errors| !errors.is_empty())
    {
        let details = errors
            .iter()
            .take(5)
            .map(|error| {
                error["message"]
                    .as_str()
                    .unwrap_or("Unknown GraphQL error")
                    .chars()
                    .take(500)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(if metadata {
            format!("GraphQL metadata introspection failed: {details}")
        } else {
            format!("GraphQL introspection failed: {details}")
        });
    }
    response.body = render_schema(introspection_schema(&payload)?, cancel)?;
    load(&response.body)?;
    Ok(response)
}

fn render_schema(schema: &Value, cancel: &AtomicBool) -> Result<String, String> {
    let mut types: Vec<_> = schema["types"]
        .as_array()
        .ok_or("GraphQL response is missing schema types")?
        .iter()
        .collect();
    if types.is_empty() {
        return Err("GraphQL schema has no types".into());
    }
    types.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    if types.len() > 10_000 {
        return Err("GraphQL schema exceeds 10000 types".into());
    }
    let implementations = introspected_implementations(&types, cancel)?;
    let mut body = String::new();
    let roots = [
        ("queryType", "query"),
        ("mutationType", "mutation"),
        ("subscriptionType", "subscription"),
    ];
    if roots
        .iter()
        .any(|(key, _)| schema[*key]["name"].is_string())
    {
        body.push_str("schema {\n");
        for (key, operation) in roots {
            if let Some(name) = schema[key]["name"].as_str() {
                let _ = writeln!(body, "  {operation}: {name}");
            }
        }
        body.push_str("}\n");
    }
    let directives = items(&schema["directives"])?;
    if directives.len() > 1000 {
        return Err("GraphQL schema exceeds 1000 directives".into());
    }
    for directive in directives {
        check_cancel(cancel)?;
        if body.len() > SCHEMA_LIMIT {
            return Err("GraphQL schema SDL exceeds 4 MiB".into());
        }
        let name = name(directive)?;
        let locations = items(&directive["locations"])?
            .iter()
            .map(|location| {
                location
                    .as_str()
                    .filter(|name| name.parse::<ast::DirectiveLocation>().is_ok())
                    .ok_or("Invalid GraphQL directive location")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if locations.is_empty() {
            return Err("GraphQL schema directive has no locations".into());
        }
        if !body.is_empty() {
            body.push('\n');
        }
        documentation(&mut body, directive, "");
        let _ = write!(body, "directive @{name}");
        let arguments = items(&directive["args"])?;
        if !arguments.is_empty() {
            body.push_str("(\n");
            for argument in arguments {
                documentation(&mut body, argument, "  ");
                let _ = writeln!(body, "  {}", input(argument)?);
            }
            body.push(')');
        }
        if directive["isRepeatable"] == true {
            body.push_str(" repeatable");
        }
        let _ = writeln!(body, " on {}", locations.join(" | "));
    }
    for entry in types {
        check_cancel(cancel)?;
        if body.len() > SCHEMA_LIMIT {
            return Err("GraphQL schema SDL exceeds 4 MiB".into());
        }
        let name = name(entry)?;
        if name.starts_with("__") {
            continue;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        documentation(&mut body, entry, "");
        match entry["kind"].as_str() {
            Some("SCALAR") => body.push_str(&format!("scalar {name}\n")),
            Some("UNION") => {
                let members = names(&entry["possibleTypes"])?;
                body.push_str(&format!("union {name} = {}\n", members.join(" | ")));
            }
            Some("ENUM") => {
                body.push_str(&format!("enum {name} {{\n"));
                for value in items(&entry["enumValues"])? {
                    documentation(&mut body, value, "  ");
                    body.push_str(&format!("  {}{}\n", self::name(value)?, deprecation(value)));
                }
                body.push_str("}\n");
            }
            Some("INPUT_OBJECT") => {
                let directive = if entry["isOneOf"] == true {
                    " @oneOf"
                } else {
                    ""
                };
                body.push_str(&format!("input {name}{directive} {{\n"));
                for field in items(&entry["inputFields"])? {
                    documentation(&mut body, field, "  ");
                    body.push_str(&format!("  {}\n", input(field)?));
                }
                body.push_str("}\n");
            }
            Some(kind @ ("OBJECT" | "INTERFACE")) => {
                let label = if kind == "OBJECT" {
                    "type"
                } else {
                    "interface"
                };
                body.push_str(&format!("{label} {name}"));
                let mut interfaces: BTreeSet<_> =
                    names(&entry["interfaces"])?.into_iter().collect();
                if kind == "OBJECT"
                    && let Some(inferred) = implementations.get(name)
                {
                    interfaces.extend(inferred);
                }
                if !interfaces.is_empty() {
                    let interfaces = interfaces.into_iter().collect::<Vec<_>>().join(" & ");
                    body.push_str(&format!(" implements {interfaces}"));
                }
                body.push_str(" {\n");
                for field in items(&entry["fields"])? {
                    check_cancel(cancel)?;
                    documentation(&mut body, field, "  ");
                    body.push_str(&format!("  {}", self::name(field)?));
                    let arguments = items(&field["args"])?;
                    if !arguments.is_empty() {
                        body.push_str("(\n");
                        for argument in arguments {
                            documentation(&mut body, argument, "    ");
                            body.push_str(&format!("    {}\n", input(argument)?));
                        }
                        body.push_str("  )");
                    }
                    body.push_str(&format!(
                        ": {}{}\n",
                        type_reference(&field["type"], 0)?,
                        deprecation(field)
                    ));
                }
                body.push_str("}\n");
            }
            _ => return Err(format!("Invalid kind for GraphQL type {name}")),
        }
    }
    if body.len() > SCHEMA_LIMIT {
        return Err("GraphQL schema SDL exceeds 4 MiB".into());
    }
    Ok(body)
}

fn introspected_implementations<'a>(
    types: &[&'a Value],
    cancel: &AtomicBool,
) -> Result<BTreeMap<&'a str, BTreeSet<&'a str>>, String> {
    let objects: BTreeSet<_> = types
        .iter()
        .filter(|entry| entry["kind"] == "OBJECT")
        .map(|entry| name(entry))
        .collect::<Result<_, _>>()?;
    let mut implementations = BTreeMap::<_, BTreeSet<_>>::new();
    let mut budget = 30_000usize;
    for entry in types.iter().filter(|entry| entry["kind"] == "INTERFACE") {
        let interface = name(entry)?;
        for member in items(&entry["possibleTypes"])? {
            check_cancel(cancel)?;
            budget = budget
                .checked_sub(1)
                .ok_or("GraphQL introspection exceeds 30000 interface memberships")?;
            let object = name(member)?;
            if !objects.contains(object) {
                return Err(format!(
                    "GraphQL interface {interface} has unknown or non-object possible type {object}"
                ));
            }
            implementations.entry(object).or_default().insert(interface);
        }
    }
    Ok(implementations)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("GraphQL introspection cancelled".into());
    }
    Ok(())
}

fn items(value: &Value) -> Result<&[Value], String> {
    if value.is_null() {
        return Ok(&[]);
    }
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "Invalid GraphQL schema list".into())
}

fn name(value: &Value) -> Result<&str, String> {
    value["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "Missing GraphQL schema name".into())
}

fn names(value: &Value) -> Result<Vec<&str>, String> {
    items(value)?.iter().map(name).collect()
}

fn type_reference(reference: &Value, depth: usize) -> Result<String, String> {
    if depth > 12 || reference.is_null() {
        return Err("Missing or excessively nested GraphQL type reference".into());
    }
    match reference["kind"].as_str() {
        Some("LIST") => Ok(format!(
            "[{}]",
            type_reference(&reference["ofType"], depth + 1)?
        )),
        Some("NON_NULL") => Ok(format!(
            "{}!",
            type_reference(&reference["ofType"], depth + 1)?
        )),
        _ => name(reference).map(str::to_owned),
    }
}

fn input(value: &Value) -> Result<String, String> {
    let default = value["defaultValue"]
        .as_str()
        .map_or_else(String::new, |value| format!(" = {value}"));
    Ok(format!(
        "{}: {}{default}",
        name(value)?,
        type_reference(&value["type"], 0)?
    ))
}

fn documentation(body: &mut String, value: &Value, indent: &str) {
    if let Some(description) = value["description"].as_str() {
        let _ = writeln!(body, "{indent}{}", Value::String(description.to_owned()));
    }
}

fn deprecation(value: &Value) -> String {
    if value["isDeprecated"] != true {
        return String::new();
    }
    value["deprecationReason"].as_str().map_or_else(
        || " @deprecated".into(),
        |reason| format!(" @deprecated(reason: {})", Value::String(reason.into())),
    )
}

pub struct Schema {
    roots: [Option<String>; 3],
    types: BTreeMap<String, TypeInfo>,
    implementations: BTreeMap<String, Vec<String>>,
    directives: BTreeMap<String, DirectiveDefinition>,
}

pub(crate) type OutputField = ast::Field<'static, String>;
pub(crate) type InputField = ast::InputValue<'static, String>;
pub(crate) type FieldType = ast::Type<'static, String>;
pub(crate) type DirectiveDefinition = ast::DirectiveDefinition<'static, String>;
pub(crate) use ast::DirectiveLocation;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Scalar,
    Object,
    Interface,
    Union,
    Enum,
    Input,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Object => "type",
            Self::Interface => "interface",
            Self::Union => "union",
            Self::Enum => "enum",
            Self::Input => "input",
        }
    }

    pub(crate) fn composite(self) -> bool {
        matches!(self, Self::Object | Self::Interface | Self::Union)
    }
}

pub(crate) struct TypeInfo {
    pub(crate) kind: Kind,
    description: Option<String>,
    pub(crate) fields: Vec<OutputField>,
    pub(crate) inputs: Vec<InputField>,
    pub(crate) values: Vec<(String, Option<String>)>,
    pub(crate) references: Vec<String>,
    pub(crate) one_of: bool,
}

impl TypeInfo {
    fn new(kind: Kind, description: Option<String>) -> Self {
        Self {
            kind,
            description,
            fields: Vec::new(),
            inputs: Vec::new(),
            values: Vec::new(),
            references: Vec::new(),
            one_of: false,
        }
    }
}

impl Schema {
    pub(crate) fn root(&self, operation: &str) -> Option<&str> {
        let index = match operation {
            "query" => 0,
            "mutation" => 1,
            "subscription" => 2,
            _ => return None,
        };
        self.roots[index].as_deref()
    }

    pub(crate) fn type_info(&self, name: &str) -> Option<&TypeInfo> {
        self.types.get(name)
    }

    pub(crate) fn output_field(&self, parent: &str, name: &str) -> Option<&OutputField> {
        static TYPE_NAME: std::sync::LazyLock<OutputField> =
            std::sync::LazyLock::new(|| OutputField {
                position: Default::default(),
                description: None,
                name: "__typename".into(),
                arguments: Vec::new(),
                field_type: FieldType::NonNullType(Box::new(FieldType::NamedType("String".into()))),
                directives: Vec::new(),
            });
        let info = self.type_info(parent)?;
        if name == "__typename" && info.kind.composite() {
            Some(&TYPE_NAME)
        } else {
            info.fields.iter().find(|field| field.name == name)
        }
    }

    pub(crate) fn directive(&self, name: &str) -> Option<&DirectiveDefinition> {
        self.directives.get(name)
    }

    pub(crate) fn fragment_overlaps(
        &self,
        parent: &str,
        target: &str,
        budget: &mut usize,
    ) -> Result<bool, String> {
        if parent == target {
            return Ok(true);
        }
        let left = self.concrete_types(parent, budget)?;
        let right = self.concrete_types(target, budget)?;
        Ok(!left.is_disjoint(&right))
    }

    fn concrete_types(&self, name: &str, budget: &mut usize) -> Result<BTreeSet<&str>, String> {
        let mut pending = vec![name];
        let mut visited = BTreeSet::new();
        let mut concrete = BTreeSet::new();
        while let Some(name) = pending.pop() {
            *budget = budget
                .checked_sub(1)
                .ok_or("GraphQL fragment type checks exceed their size limit")?;
            if !visited.insert(name) {
                continue;
            }
            let (name, info) = self
                .types
                .get_key_value(name)
                .ok_or_else(|| format!("Unknown GraphQL fragment type {name}"))?;
            match info.kind {
                Kind::Object => {
                    concrete.insert(name.as_str());
                }
                Kind::Interface => {
                    if let Some(children) = self.implementations.get(name) {
                        pending.extend(children.iter().map(String::as_str));
                    }
                }
                Kind::Union => pending.extend(info.references.iter().map(String::as_str)),
                _ => {}
            }
        }
        Ok(concrete)
    }
}

pub fn load(text: &str) -> Result<Schema, String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() || text.len() > SCHEMA_LIMIT {
        return Err("Enter GraphQL SDL or introspection JSON up to 4 MiB".into());
    }
    if text.starts_with('{') {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("Invalid GraphQL introspection JSON: {error}"))?;
        let sdl = render_schema(introspection_schema(&value)?, &AtomicBool::new(false))?;
        return parse_sdl(&sdl);
    }
    parse_sdl(text)
}

fn introspection_schema(value: &Value) -> Result<&Value, String> {
    value
        .pointer("/data/__schema")
        .or_else(|| value.get("__schema"))
        .or_else(|| value.get("types").map(|_| value))
        .filter(|schema| schema.is_object())
        .ok_or_else(|| "GraphQL introspection JSON is missing __schema".into())
}

fn parse_sdl(text: &str) -> Result<Schema, String> {
    let document = ast::parse_schema::<String>(text)
        .map_err(|error| format!("Invalid GraphQL schema SDL: {error}"))?
        .into_static();
    let mut roots = None;
    let mut types = BTreeMap::new();
    let mut extensions = Vec::new();
    let mut directives = BTreeMap::new();
    for definition in document.definitions {
        match definition {
            ast::Definition::SchemaDefinition(schema) => {
                if roots
                    .replace([schema.query, schema.mutation, schema.subscription])
                    .is_some()
                {
                    return Err("GraphQL schema declares operation roots more than once".into());
                }
            }
            ast::Definition::TypeDefinition(definition) => {
                let (name, info) = type_definition(definition);
                if types.insert(name.clone(), info).is_some() {
                    return Err(format!("GraphQL schema defines {name} more than once"));
                }
            }
            ast::Definition::TypeExtension(extension) => extensions.push(extension),
            ast::Definition::DirectiveDefinition(definition) => {
                let name = definition.name.clone();
                if definition.locations.is_empty()
                    || definition
                        .arguments
                        .iter()
                        .map(|arg| arg.name.as_str())
                        .collect::<BTreeSet<_>>()
                        .len()
                        != definition.arguments.len()
                    || directives.insert(name.clone(), definition).is_some()
                {
                    return Err(format!("Invalid or duplicate GraphQL directive @{name}"));
                }
                if directives.len() > 1000 {
                    return Err("GraphQL schema exceeds 1000 directives".into());
                }
            }
        }
    }
    for extension in extensions {
        let (name, extension) = type_extension(extension);
        let info = types
            .get_mut(&name)
            .filter(|info| info.kind == extension.kind)
            .ok_or_else(|| format!("GraphQL schema extends unknown or incompatible type {name}"))?;
        info.fields.extend(extension.fields);
        info.inputs.extend(extension.inputs);
        info.values.extend(extension.values);
        info.references.extend(extension.references);
        info.one_of |= extension.one_of;
    }
    if types.is_empty() || types.len() > 10_000 {
        return Err("GraphQL schema must contain 1 to 10000 types".into());
    }
    let field_total: usize = types
        .values()
        .map(|info| {
            info.fields.len()
                + info.inputs.len()
                + info.values.len()
                + info.references.len()
                + info
                    .fields
                    .iter()
                    .map(|field| field.arguments.len())
                    .sum::<usize>()
        })
        .sum::<usize>()
        + directives
            .values()
            .map(|directive| directive.arguments.len() + directive.locations.len())
            .sum::<usize>();
    if field_total > 30_000 {
        return Err("GraphQL schema exceeds 30000 fields, arguments and references".into());
    }
    for name in ["Int", "Float", "String", "Boolean", "ID"] {
        types
            .entry(name.into())
            .or_insert_with(|| TypeInfo::new(Kind::Scalar, None));
    }
    for directive in directives.values() {
        for argument in &directive.arguments {
            let input = named_type(&argument.value_type);
            if !types
                .get(input)
                .is_some_and(|info| matches!(info.kind, Kind::Scalar | Kind::Enum | Kind::Input))
            {
                return Err(format!(
                    "GraphQL directive @{}.{} uses unknown or incompatible input type {input}",
                    directive.name, argument.name
                ));
            }
        }
    }
    let roots = roots.unwrap_or_else(|| {
        ["Query", "Mutation", "Subscription"].map(|name| {
            types
                .get(name)
                .filter(|info| info.kind == Kind::Object)
                .map(|_| name.to_owned())
        })
    });
    for root in roots.iter().flatten() {
        if !types
            .get(root)
            .is_some_and(|info| info.kind == Kind::Object)
        {
            return Err(format!(
                "GraphQL operation root {root} must be an object type"
            ));
        }
    }
    let mut implementations = BTreeMap::<String, Vec<String>>::new();
    for (name, info) in &types {
        if info.one_of
            && (info.inputs.is_empty()
                || info.inputs.iter().any(|input| {
                    matches!(input.value_type, ast::Type::NonNullType(_))
                        || input.default_value.is_some()
                }))
        {
            return Err(format!(
                "GraphQL @oneOf input {name} requires nullable fields without default values"
            ));
        }
        if matches!(info.kind, Kind::Object | Kind::Interface) {
            for interface in &info.references {
                if !types
                    .get(interface)
                    .is_some_and(|info| info.kind == Kind::Interface)
                {
                    return Err(format!(
                        "GraphQL type {name} implements unknown or non-interface type {interface}"
                    ));
                }
                implementations
                    .entry(interface.clone())
                    .or_default()
                    .push(name.clone());
            }
        } else if info.kind == Kind::Union {
            for member in &info.references {
                if !types
                    .get(member)
                    .is_some_and(|info| info.kind == Kind::Object)
                {
                    return Err(format!(
                        "GraphQL union {name} contains unknown or non-object type {member}"
                    ));
                }
            }
        }
    }
    Ok(Schema {
        roots,
        types,
        implementations,
        directives,
    })
}

fn type_definition(definition: ast::TypeDefinition<'static, String>) -> (String, TypeInfo) {
    use ast::TypeDefinition::*;
    match definition {
        Scalar(value) => (value.name, TypeInfo::new(Kind::Scalar, value.description)),
        Object(value) => (
            value.name,
            TypeInfo {
                fields: value.fields,
                references: value.implements_interfaces,
                ..TypeInfo::new(Kind::Object, value.description)
            },
        ),
        Interface(value) => (
            value.name,
            TypeInfo {
                fields: value.fields,
                references: value.implements_interfaces,
                ..TypeInfo::new(Kind::Interface, value.description)
            },
        ),
        Union(value) => (
            value.name,
            TypeInfo {
                references: value.types,
                ..TypeInfo::new(Kind::Union, value.description)
            },
        ),
        Enum(value) => (
            value.name,
            TypeInfo {
                values: value
                    .values
                    .into_iter()
                    .map(|value| (value.name, value.description))
                    .collect(),
                ..TypeInfo::new(Kind::Enum, value.description)
            },
        ),
        InputObject(value) => (
            value.name,
            TypeInfo {
                inputs: value.fields,
                one_of: value
                    .directives
                    .iter()
                    .any(|directive| directive.name == "oneOf"),
                ..TypeInfo::new(Kind::Input, value.description)
            },
        ),
    }
}

fn type_extension(extension: ast::TypeExtension<'static, String>) -> (String, TypeInfo) {
    use ast::TypeExtension::*;
    match extension {
        Scalar(value) => (value.name, TypeInfo::new(Kind::Scalar, None)),
        Object(value) => (
            value.name,
            TypeInfo {
                fields: value.fields,
                references: value.implements_interfaces,
                ..TypeInfo::new(Kind::Object, None)
            },
        ),
        Interface(value) => (
            value.name,
            TypeInfo {
                fields: value.fields,
                references: value.implements_interfaces,
                ..TypeInfo::new(Kind::Interface, None)
            },
        ),
        Union(value) => (
            value.name,
            TypeInfo {
                references: value.types,
                ..TypeInfo::new(Kind::Union, None)
            },
        ),
        Enum(value) => (
            value.name,
            TypeInfo {
                values: value
                    .values
                    .into_iter()
                    .map(|value| (value.name, value.description))
                    .collect(),
                ..TypeInfo::new(Kind::Enum, None)
            },
        ),
        InputObject(value) => (
            value.name,
            TypeInfo {
                inputs: value.fields,
                one_of: value
                    .directives
                    .iter()
                    .any(|directive| directive.name == "oneOf"),
                ..TypeInfo::new(Kind::Input, None)
            },
        ),
    }
}

enum SchemaEntry<'a> {
    Type(&'a str, &'a TypeInfo),
    Output(&'a OutputField),
    Input(&'a InputField),
    Enum(&'a str, &'a Option<String>),
    TypeName,
}

impl<'a> SchemaEntry<'a> {
    fn child(&self, schema: &'a Schema, name: &str, subscription_root: bool) -> Option<Self> {
        if name == "__typename" {
            return self
                .allows_typename(schema, subscription_root)
                .then_some(Self::TypeName);
        }
        if let Self::Output(field) = self {
            if let Some(argument) = field
                .arguments
                .iter()
                .find(|argument| argument.name == name)
            {
                return Some(Self::Input(argument));
            }
        }
        let (_, info) = self.entry_type(schema)?;
        if let Some(field) = info.fields.iter().find(|field| field.name == name) {
            Some(Self::Output(field))
        } else if let Some(field) = info.inputs.iter().find(|field| field.name == name) {
            Some(Self::Input(field))
        } else if let Some((value, description)) =
            info.values.iter().find(|(value, _)| value == name)
        {
            Some(Self::Enum(value, description))
        } else {
            let reference = info
                .references
                .iter()
                .find(|reference| reference.as_str() == name)?;
            schema
                .type_info(reference)
                .map(|info| Self::Type(reference, info))
        }
    }

    fn entry_type(&self, schema: &'a Schema) -> Option<(&'a str, &'a TypeInfo)> {
        let name = match self {
            Self::Type(name, info) => return Some((name, info)),
            Self::Output(field) => named_type(&field.field_type),
            Self::Input(field) => named_type(&field.value_type),
            Self::Enum(_, _) | Self::TypeName => return None,
        };
        schema.type_info(name).map(|info| (name, info))
    }

    fn allows_typename(&self, schema: &Schema, subscription_root: bool) -> bool {
        !subscription_root
            && self
                .entry_type(schema)
                .is_some_and(|(_, info)| info.kind.composite())
    }
}

const SCHEMA_PATH_LIMIT: usize = 4096;

fn schema_entry<'a>(schema: &'a Schema, path: &str) -> Result<SchemaEntry<'a>, String> {
    if path.len() > SCHEMA_PATH_LIMIT {
        return Err("GraphQL schema path exceeds 4 KiB".into());
    }
    let mut parts = path.split('.');
    let selector = parts.next().unwrap_or_default();
    let subscription = selector == "subscription" && schema.root(selector).is_some();
    let root = schema.root(selector).unwrap_or(selector);
    let (name, info) = schema
        .types
        .get_key_value(root)
        .ok_or_else(|| format!("GraphQL type {root} was not found"))?;
    let mut entry = SchemaEntry::Type(name, info);
    for (depth, part) in parts.enumerate() {
        entry = entry
            .child(schema, part, depth == 0 && subscription)
            .ok_or_else(|| format!("GraphQL schema entry {path} was not found"))?;
    }
    Ok(entry)
}

pub fn describe(schema: &Schema, path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(schema
            .types
            .iter()
            .take(500)
            .map(|(name, info)| format!("{} {name}", info.kind.label()))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let entry = schema_entry(schema, path)?;
    let mut output = String::new();
    match &entry {
        SchemaEntry::Type(name, info) => {
            let directive = if info.one_of { " @oneOf" } else { "" };
            let _ = writeln!(output, "{} {name}{directive}", info.kind.label());
            if let Some(description) = &info.description {
                let _ = writeln!(output, "{description}");
            }
            for field in info.fields.iter().take(500) {
                let _ = writeln!(output, "  {}", field_signature(field));
            }
            for field in info.inputs.iter().take(500) {
                let _ = writeln!(output, "  {}", argument_signature(field));
                write_description(&mut output, field.description.as_deref());
            }
            for (value, description) in info.values.iter().take(500) {
                let _ = writeln!(output, "  {value}");
                write_description(&mut output, description.as_deref());
            }
            for reference in info.references.iter().take(500) {
                let _ = writeln!(output, "  → {reference}");
            }
        }
        SchemaEntry::Output(field) => {
            let _ = writeln!(output, "{}{}", path_prefix(path), field_signature(field));
            write_description(&mut output, field.description.as_deref());
            for argument in field.arguments.iter().take(500) {
                let mut signature = argument_signature(argument);
                if is_required(argument) {
                    signature.push_str(" (required)");
                }
                let _ = writeln!(output, "  {signature}");
                write_description(&mut output, argument.description.as_deref());
            }
        }
        SchemaEntry::Input(field) => {
            let _ = writeln!(output, "{}{}", path_prefix(path), argument_signature(field));
            write_description(&mut output, field.description.as_deref());
        }
        SchemaEntry::Enum(value, description) => {
            let _ = writeln!(output, "{}{value}", path_prefix(path));
            write_description(&mut output, description.as_deref());
        }
        SchemaEntry::TypeName => {
            let _ = writeln!(output, "{}__typename: String!", path_prefix(path));
            output.push_str("    The name of the concrete object type at this selection.\n");
        }
    }
    Ok(output)
}

fn path_prefix(path: &str) -> &str {
    path.rfind('.').map_or("", |index| &path[..=index])
}

fn write_description(output: &mut String, description: Option<&str>) {
    if let Some(description) = description {
        for line in description.lines() {
            let _ = writeln!(output, "    {line}");
        }
    }
}

pub fn completion_parts<'a>(schema: &Schema, selector: &'a str) -> (&'a str, &'a str) {
    let selector = selector.trim();
    if selector.len() > SCHEMA_PATH_LIMIT {
        return (selector, "");
    }
    if let Some((parent, prefix)) = selector.rsplit_once('.') {
        return (parent.trim(), prefix.trim());
    }
    if schema.root(selector).is_some() || schema.type_info(selector).is_some() {
        (selector, "")
    } else {
        ("", selector)
    }
}

pub fn complete(schema: &Schema, parent: &str, prefix: &str) -> Result<Vec<String>, String> {
    let parent = parent.trim();
    let prefix = prefix.trim();
    if parent.is_empty() {
        return Ok(schema
            .types
            .keys()
            .filter(|name| name.starts_with(prefix))
            .take(100)
            .cloned()
            .collect());
    }
    let entry = schema_entry(schema, parent)?;
    let mut names = Vec::new();
    if let SchemaEntry::Output(field) = &entry {
        names.extend(
            field
                .arguments
                .iter()
                .map(|argument| argument.name.as_str()),
        );
    }
    if let Some((_, info)) = entry.entry_type(schema) {
        names.extend(
            info.fields
                .iter()
                .map(|field| field.name.as_str())
                .chain(info.inputs.iter().map(|field| field.name.as_str()))
                .chain(info.values.iter().map(|(value, _)| value.as_str()))
                .chain(info.references.iter().map(String::as_str)),
        );
    }
    let subscription = parent == "subscription" && schema.root(parent).is_some();
    if entry.allows_typename(schema, subscription) {
        names.push("__typename");
    }
    names.retain(|name| name.starts_with(prefix));
    names.sort_unstable();
    names.dedup();
    Ok(names.into_iter().take(100).map(str::to_owned).collect())
}
pub fn build_operation(schema: &Schema, kind: &str, field: &str) -> Result<String, String> {
    let kind = kind.trim();
    let field = operation_field(schema, kind, field.trim())?;
    let mut output = format!("{kind} Generated_{}", field.name);
    if !field.arguments.is_empty() {
        let definitions = field
            .arguments
            .iter()
            .map(|argument| format!("{}{}", '$', argument_signature(argument)))
            .collect::<Vec<_>>();
        let _ = write!(output, "({})", definitions.join(", "));
    }
    let _ = write!(output, " {{\n  {}", field.name);
    if !field.arguments.is_empty() {
        let arguments = field
            .arguments
            .iter()
            .map(|argument| format!("{}: {}{}", argument.name, '$', argument.name))
            .collect::<Vec<_>>();
        let _ = write!(output, "({})", arguments.join(", "));
    }
    write_selection(&mut output, schema, named_type(&field.field_type), 1);
    output.push_str("\n}\n");
    Ok(output)
}

fn operation_field<'a>(
    schema: &'a Schema,
    kind: &str,
    field: &str,
) -> Result<&'a OutputField, String> {
    let root = schema
        .root(kind)
        .ok_or_else(|| format!("GraphQL schema has no {kind} root"))?;
    if kind == "subscription" && field == "__typename" {
        return Err("GraphQL __typename is unavailable at the subscription root".into());
    }
    schema
        .output_field(root, field)
        .ok_or_else(|| format!("GraphQL field {root}.{field} was not found"))
}

fn write_selection(output: &mut String, schema: &Schema, name: &str, depth: usize) {
    let Some(info) = schema.type_info(name).filter(|info| info.kind.composite()) else {
        return;
    };
    output.push_str(" {\n");
    let indent = "  ".repeat(depth + 1);
    let _ = writeln!(output, "{indent}__typename");
    if depth < 3 {
        if info.kind == Kind::Union {
            for reference in info.references.iter().take(2) {
                if !schema
                    .type_info(reference)
                    .is_some_and(|member| member.kind == Kind::Object)
                {
                    continue;
                }
                let _ = write!(output, "{indent}... on {reference}");
                write_selection(output, schema, reference, depth + 1);
                output.push('\n');
            }
        } else {
            for field in info
                .fields
                .iter()
                .filter(|field| {
                    !field.name.starts_with("__") && !field.arguments.iter().any(is_required)
                })
                .take(4)
            {
                let _ = write!(output, "{indent}{}", field.name);
                write_selection(output, schema, named_type(&field.field_type), depth + 1);
                output.push('\n');
            }
        }
    }
    let _ = write!(output, "{}}}", "  ".repeat(depth));
}

pub fn build_variables(schema: &Schema, kind: &str, field: &str) -> Result<String, String> {
    let field = operation_field(schema, kind.trim(), field.trim())?;
    let mut variables = serde_json::Map::new();
    let mut budget = 4096;
    for argument in field
        .arguments
        .iter()
        .filter(|argument| is_required(argument))
    {
        let sample = input_example(schema, &argument.value_type, &mut Vec::new(), &mut budget)?;
        variables.insert(argument.name.clone(), sample);
    }
    serde_json::to_string_pretty(&variables)
        .map_err(|_| "Could not format GraphQL variables".into())
}

fn input_example<'a>(
    schema: &'a Schema,
    ty: &'a FieldType,
    path: &mut Vec<&'a str>,
    budget: &mut usize,
) -> Result<Value, String> {
    *budget = budget
        .checked_sub(1)
        .ok_or("Generated GraphQL variables exceed 4096 values")?;
    match ty {
        ast::Type::NonNullType(inner) => input_example(schema, inner, path, budget),
        ast::Type::ListType(_) => Ok(Value::Array(Vec::new())),
        ast::Type::NamedType(name) => {
            let info = schema
                .type_info(name)
                .ok_or_else(|| format!("Unknown GraphQL input type {name}"))?;
            match info.kind {
                Kind::Scalar => Ok(match name.as_str() {
                    "Boolean" => Value::Bool(false),
                    "Int" | "Float" => Value::from(0),
                    _ => Value::String("example".into()),
                }),
                Kind::Enum => info
                    .values
                    .first()
                    .map(|(value, _)| Value::String(value.clone()))
                    .ok_or_else(|| format!("GraphQL enum {name} has no values")),
                Kind::Input => {
                    if path.len() >= 32 || path.contains(&name.as_str()) {
                        return Err(format!(
                            "Cannot generate a finite required input example for {name}"
                        ));
                    }
                    path.push(name);
                    let mut value = serde_json::Map::new();
                    if info.one_of {
                        let mut selected = None;
                        for field in &info.inputs {
                            let depth = path.len();
                            let example = input_example(schema, &field.value_type, path, budget);
                            path.truncate(depth);
                            if let Ok(example) = example {
                                selected = Some((field.name.clone(), example));
                                break;
                            }
                        }
                        let (field, example) = selected.ok_or_else(|| {
                            format!("Cannot generate a finite @oneOf input example for {name}")
                        })?;
                        value.insert(field, example);
                    } else {
                        for field in info.inputs.iter().filter(|field| is_required(field)) {
                            value.insert(
                                field.name.clone(),
                                input_example(schema, &field.value_type, path, budget)?,
                            );
                        }
                    }
                    path.pop();
                    Ok(Value::Object(value))
                }
                _ => Err(format!("GraphQL type {name} cannot be used as an input")),
            }
        }
    }
}

fn is_required(input: &InputField) -> bool {
    matches!(input.value_type, ast::Type::NonNullType(_)) && input.default_value.is_none()
}

fn field_signature(field: &OutputField) -> String {
    if field.arguments.is_empty() {
        return format!("{}: {}", field.name, field.field_type);
    }
    let arguments = field
        .arguments
        .iter()
        .map(argument_signature)
        .collect::<Vec<_>>();
    format!(
        "{}({}): {}",
        field.name,
        arguments.join(", "),
        field.field_type
    )
}

fn argument_signature(input: &InputField) -> String {
    let default = input
        .default_value
        .as_ref()
        .map_or_else(String::new, |value| format!(" = {value}"));
    format!("{}: {}{default}", input.name, input.value_type)
}

pub(crate) fn named_type(kind: &FieldType) -> &str {
    match kind {
        ast::Type::NamedType(name) => name,
        ast::Type::ListType(element) | ast::Type::NonNullType(element) => named_type(element),
    }
}
