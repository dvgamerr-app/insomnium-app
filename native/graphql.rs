use std::collections::{BTreeMap, BTreeSet};

use graphql_parser::query as ast;
use serde_json::{Map, Value};

use crate::schema::{self, DirectiveLocation, Kind, Schema};

const INPUT_LIMIT: usize = 1024 * 1024;
const SELECTION_LIMIT: usize = 10_000;

type Operation<'a> = ast::OperationDefinition<'a, String>;
type SelectionSet<'a> = ast::SelectionSet<'a, String>;
type Variable<'a> = ast::VariableDefinition<'a, String>;
type Fragment<'a> = ast::FragmentDefinition<'a, String>;

struct Envelope {
    query: String,
    operation: Option<String>,
    variables: Map<String, Value>,
    extensions: Option<Value>,
}

pub fn operations(body: &str) -> Result<Vec<String>, String> {
    let envelope = envelope(body, "", "")?;
    let document = parse(&envelope.query)?;
    let index = index(&document)?;
    Ok(index
        .operations
        .iter()
        .filter_map(|operation| view(operation).name.map(str::to_owned))
        .collect())
}

pub fn reference_cursor(body: &str, offset: usize, mouse: bool) -> Option<(usize, usize)> {
    let (before, after) = (body.get(..offset)?, body.get(offset..)?);
    let before = if mouse
        && before.bytes().next_back().is_some_and(name_byte)
        && !after.bytes().next().is_some_and(name_byte)
    {
        &before[..before.len() - 1]
    } else {
        before
    };
    let line = 1 + before.matches(['\r', '\n']).count() - before.matches("\r\n").count();
    let column = before.rsplit(['\n', '\r']).next()?.chars().count() + 1;
    Some((line, column))
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub fn referenced_type(
    schema: &Schema,
    body: &str,
    line: usize,
    column: usize,
) -> Result<Option<String>, String> {
    if body.len() > INPUT_LIMIT {
        return Err("GraphQL document must fit within 1 MiB".into());
    }
    // Navigation needs scalar columns even where the lexer expands whitespace tabs.
    let normalized;
    let body = if body.contains(['\t', '\r', '\u{feff}']) {
        normalized = body
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace(['\t', '\u{feff}'], " ");
        &normalized
    } else {
        body
    };
    let document = parse(body)?;
    let lines: Vec<&str> = body.lines().collect();
    let fragment_types = document
        .definitions
        .iter()
        .filter_map(|definition| {
            let ast::Definition::Fragment(fragment) = definition else {
                return None;
            };
            let ast::TypeCondition::On(parent) = &fragment.type_condition;
            Some((fragment.name.as_str(), parent.as_str()))
        })
        .collect::<BTreeMap<_, _>>();
    let cursor = (line, column);
    for definition in &document.definitions {
        let (parent, selections) = match definition {
            ast::Definition::Operation(operation) => {
                let operation = view(operation);
                for variable in operation.variables {
                    if let Some(target) = variable_type_at(variable, &lines, cursor)
                        && schema.type_info(target).is_some()
                    {
                        return Ok(Some(target.to_owned()));
                    }
                }
                let Some(parent) = schema.root(operation.kind) else {
                    continue;
                };
                (parent, operation.selections)
            }
            ast::Definition::Fragment(fragment) => {
                let ast::TypeCondition::On(parent) = &fragment.type_condition;
                if schema.type_info(parent).is_some()
                    && header_token_at(
                        &lines,
                        fragment.position,
                        cursor,
                        &["fragment", &fragment.name, "on", parent],
                    )
                {
                    return Ok(Some(parent.to_owned()));
                }
                (parent.as_str(), &fragment.selection_set)
            }
        };
        if let Some(target) = reference_at(
            schema,
            parent,
            selections,
            &lines,
            cursor,
            &fragment_types,
            0,
        ) {
            return Ok(Some(target));
        }
    }
    Ok(None)
}

fn variable_type_at<'a>(
    variable: &'a Variable<'_>,
    lines: &[&str],
    cursor: (usize, usize),
) -> Option<&'a str> {
    let mut expected = vec!["$", variable.name.as_str(), ":"];
    let mut kind = &variable.var_type;
    let target = loop {
        match kind {
            ast::Type::ListType(element) => {
                expected.push("[");
                kind = element;
            }
            ast::Type::NonNullType(element) => kind = element,
            ast::Type::NamedType(name) => break name.as_str(),
        }
    };
    expected.push(target);
    header_token_at(lines, variable.position, cursor, &expected).then_some(target)
}

fn reference_at(
    schema: &Schema,
    parent: &str,
    selections: &SelectionSet<'_>,
    lines: &[&str],
    cursor: (usize, usize),
    fragment_types: &BTreeMap<&str, &str>,
    depth: usize,
) -> Option<String> {
    if depth >= 64 {
        return None;
    }
    for selection in &selections.items {
        match selection {
            ast::Selection::Field(field) => {
                let Some(output) = schema.output_field(parent, &field.name) else {
                    continue;
                };
                let target = schema::named_type(&output.field_type);
                if field_at(field, lines, cursor) {
                    return Some(target.to_owned());
                }
                if let Some(target) = reference_at(
                    schema,
                    target,
                    &field.selection_set,
                    lines,
                    cursor,
                    fragment_types,
                    depth + 1,
                ) {
                    return Some(target);
                }
            }
            ast::Selection::InlineFragment(fragment) => {
                let parent = fragment
                    .type_condition
                    .as_ref()
                    .map_or(parent, |condition| {
                        let ast::TypeCondition::On(name) = condition;
                        name
                    });
                if fragment.type_condition.is_some()
                    && schema.type_info(parent).is_some()
                    && header_token_at(lines, fragment.position, cursor, &["on", parent])
                {
                    return Some(parent.to_owned());
                }
                if let Some(target) = reference_at(
                    schema,
                    parent,
                    &fragment.selection_set,
                    lines,
                    cursor,
                    fragment_types,
                    depth + 1,
                ) {
                    return Some(target);
                }
            }
            ast::Selection::FragmentSpread(spread) => {
                if let Some(target) = fragment_types.get(spread.fragment_name.as_str())
                    && schema.type_info(target).is_some()
                    && header_token_at(lines, spread.position, cursor, &[&spread.fragment_name])
                {
                    return Some((*target).into());
                }
            }
        }
    }
    None
}

fn header_token_at(
    lines: &[&str],
    start: graphql_parser::Pos,
    cursor: (usize, usize),
    expected: &[&str],
) -> bool {
    let (line, column) = cursor;
    if line < start.line || (line == start.line && column < start.column) {
        return false;
    }
    let mut matched = 0;
    for (index, text) in lines
        .iter()
        .enumerate()
        .take(line)
        .skip(start.line.saturating_sub(1))
    {
        let first_column = if index + 1 == start.line {
            start.column
        } else {
            1
        };
        let mut characters = (1..)
            .zip(text.char_indices())
            .skip_while(|(column, _)| *column < first_column)
            .peekable();
        while let Some((position, (byte, character))) = characters.next() {
            if character == '#' {
                break;
            }
            if character.is_ascii_whitespace() || matches!(character, ',' | '\u{feff}') {
                continue;
            }
            if character.is_ascii_alphabetic() || character == '_' {
                while characters
                    .peek()
                    .is_some_and(|(_, (_, ch))| ch.is_ascii_alphanumeric() || *ch == '_')
                {
                    characters.next();
                }
            } else if !matches!(character, '$' | ':' | '[') {
                return false;
            }
            let end = characters.peek().map_or(text.len(), |(_, (byte, _))| *byte);
            let token = &text[byte..end];
            if expected[matched] != token {
                return false;
            }
            matched += 1;
            if matched == expected.len() {
                return index + 1 == line && (position..position + token.len()).contains(&column);
            }
        }
    }
    false
}

fn field_at(field: &ast::Field<'_, String>, lines: &[&str], cursor: (usize, usize)) -> bool {
    let (line, column) = cursor;
    let start_line = field.position.line;
    let start_column = field.position.column;
    let token = field.alias.as_ref().unwrap_or(&field.name);
    if line == start_line && (start_column..start_column + token.len()).contains(&column) {
        return true;
    }
    if field.alias.is_none() || line < start_line {
        return false;
    }
    let mut separator = false;
    for (line_index, text) in lines.iter().enumerate().take(line).skip(start_line - 1) {
        let first_column = if line_index + 1 == start_line {
            start_column + token.len()
        } else {
            1
        };
        for (position, (_, character)) in (1..)
            .zip(text.char_indices())
            .skip_while(|(column, _)| *column < first_column)
        {
            match character {
                '#' => break,
                ' ' | '\t' | '\r' | '\u{feff}' | ',' => continue,
                ':' if !separator => separator = true,
                _ => {
                    return separator
                        && line == line_index + 1
                        && (position..position + field.name.len()).contains(&column);
                }
            }
        }
    }
    false
}

pub(crate) fn validate_operation(envelope: &Value, check_document: bool) -> Result<(), String> {
    let query = envelope
        .get("query")
        .and_then(Value::as_str)
        .filter(|query| !query.trim().is_empty())
        .ok_or("GraphQL envelope requires a nonempty query string")?;
    if envelope
        .get("extensions")
        .is_some_and(|v| !v.is_null() && !v.is_object())
    {
        return Err("GraphQL extensions must be a JSON object".into());
    }
    let name = match envelope.get("operationName") {
        Some(Value::String(name)) => Some(name.as_str()),
        None | Some(Value::Null) => None,
        _ => return Err("GraphQL operationName must be a string".into()),
    };
    let empty = Map::new();
    let variables = match envelope.get("variables") {
        Some(Value::Object(values)) => values,
        None | Some(Value::Null) => &empty,
        _ => return Err("GraphQL variables must be a JSON object".into()),
    };
    if !check_document {
        return Ok(());
    }
    if query.len() > INPUT_LIMIT {
        return Err("GraphQL document must fit within 1 MiB".into());
    }
    let document = parse(query)?;
    let index = index(&document)?;
    let operation = selected(&index, name)?;
    validate_selected(None, &index, &operation, variables)
}

pub fn prepare(body: &str, operation_name: &str, variables_json: &str) -> Result<String, String> {
    let envelope = envelope(body, operation_name, variables_json)?;
    let document = parse(&envelope.query)?;
    let index = index(&document)?;
    let operation = selected(&index, envelope.operation.as_deref())?;
    validate_selected(None, &index, &operation, &envelope.variables)?;
    let mut result = Map::new();
    result.insert("query".into(), Value::String(envelope.query.clone()));
    if let Some(name) = operation.name {
        result.insert("operationName".into(), Value::String(name.into()));
    }
    if !envelope.variables.is_empty() {
        result.insert("variables".into(), Value::Object(envelope.variables));
    }
    if let Some(extensions) = envelope.extensions {
        result.insert("extensions".into(), extensions);
    }
    serde_json::to_string(&result).map_err(|error| error.to_string())
}

pub fn lint(
    schema: Option<&Schema>,
    body: &str,
    operation_name: &str,
    variables_json: &str,
) -> Result<String, String> {
    let envelope = envelope(body, operation_name, variables_json)?;
    let document = parse(&envelope.query)?;
    let index = index(&document)?;
    let operation = selected(&index, envelope.operation.as_deref())?;
    validate_selected(schema, &index, &operation, &envelope.variables)?;
    let name = operation.name.unwrap_or("(anonymous)");
    let checks = if schema.is_some() {
        "syntax, variables and schema selections"
    } else {
        "syntax and variables"
    };
    Ok(format!(
        "GraphQL {} {name} passed {checks} checks.",
        operation.kind
    ))
}

fn validate_selected<'doc>(
    schema: Option<&Schema>,
    index: &Index<'_, 'doc>,
    operation: &OperationView<'_, 'doc>,
    variables: &Map<String, Value>,
) -> Result<(), String> {
    check_fragment_usage(index)?;
    check_variables(schema, operation, variables)?;
    validate_selections(schema, index, operation, variables)
}

fn envelope(body: &str, operation: &str, variables: &str) -> Result<Envelope, String> {
    if body.len() > INPUT_LIMIT || variables.len() > INPUT_LIMIT {
        return Err("GraphQL document and variables must each fit within 1 MiB".into());
    }
    let body = body.trim();
    if body.is_empty() {
        return Err("Enter a GraphQL operation".into());
    }
    let (query, mut name, mut values, extensions) =
        if let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(body) {
            let query = match object.remove("query") {
                Some(Value::String(query)) if !query.trim().is_empty() => query,
                _ => return Err("GraphQL envelope requires a nonempty query string".into()),
            };
            let name = match object.remove("operationName") {
                Some(Value::String(name)) => Some(name),
                None | Some(Value::Null) => None,
                _ => return Err("GraphQL operationName must be a string".into()),
            };
            let variables = match object.remove("variables") {
                Some(Value::Object(values)) => values,
                None | Some(Value::Null) => Map::new(),
                _ => return Err("GraphQL variables must be a JSON object".into()),
            };
            let extensions = match object.remove("extensions") {
                value @ Some(Value::Object(_)) => value,
                None | Some(Value::Null) => None,
                _ => return Err("GraphQL extensions must be a JSON object".into()),
            };
            (query, name, variables, extensions)
        } else {
            (body.to_owned(), None, Map::new(), None)
        };
    if !operation.trim().is_empty() {
        name = Some(operation.trim().to_owned());
    }
    if !variables.trim().is_empty() {
        values = serde_json::from_str::<Map<String, Value>>(variables).map_err(|error| {
            format!(
                "Invalid GraphQL variables JSON object at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
    }
    Ok(Envelope {
        query,
        operation: name,
        variables: values,
        extensions,
    })
}

#[path = "graphql_variables.rs"]
mod variable_directives;

type VariableDirectives = BTreeMap<graphql_parser::Pos, Vec<ast::Directive<'static, String>>>;

struct Parsed {
    definitions: Vec<ast::Definition<'static, String>>,
    variable_directives: VariableDirectives,
}

fn parse(query: &str) -> Result<Parsed, String> {
    let mut variable_directives = BTreeMap::new();
    let document = match ast::parse_query::<String>(query) {
        Ok(document) => document.into_static(),
        Err(error) => {
            if !query.contains('@') || !query.contains('$') {
                return Err(format!("Invalid GraphQL operation: {error}"));
            }
            let (masked, groups) = variable_directives::separate(query)?;
            if groups.is_empty() {
                return Err(format!("Invalid GraphQL operation: {error}"));
            }
            let document = ast::parse_query::<String>(&masked)
                .map_err(|e| format!("Invalid GraphQL operation: {e}"))?
                .into_static();
            let variables: Vec<_> = document
                .definitions
                .iter()
                .filter_map(|definition| match definition {
                    ast::Definition::Operation(op) => Some(view(op).variables),
                    _ => None,
                })
                .flatten()
                .collect();
            for (index, directives) in groups {
                let variable = variables
                    .get(index)
                    .ok_or("Invalid GraphQL variable directive position")?;
                variable_directives
                    .entry(variable.position)
                    .or_insert_with(Vec::new)
                    .extend(directives);
            }
            document
        }
    };
    Ok(Parsed {
        definitions: document.definitions,
        variable_directives,
    })
}

struct Index<'a, 'doc> {
    variable_directives: &'a VariableDirectives,
    operations: Vec<&'a Operation<'doc>>,
    fragments: BTreeMap<&'a str, &'a Fragment<'doc>>,
}

fn check_fragment_usage(index: &Index<'_, '_>) -> Result<(), String> {
    if index.fragments.is_empty() {
        return Ok(());
    }
    let mut budget = SELECTION_LIMIT;
    let mut pending = Vec::new();
    for operation in &index.operations {
        collect_spreads(view(operation).selections, &mut pending, &mut budget)?;
    }
    let mut used = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if used.insert(name) {
            let fragment = index
                .fragments
                .get(name)
                .ok_or_else(|| format!("Unknown GraphQL fragment {name}"))?;
            collect_spreads(&fragment.selection_set, &mut pending, &mut budget)?;
        }
    }
    if let Some(unused) = index.fragments.keys().find(|name| !used.contains(**name)) {
        return Err(format!(
            "GraphQL fragment {unused} is declared but not used"
        ));
    }
    Ok(())
}

fn collect_spreads<'a>(
    selections: &'a SelectionSet<'_>,
    spreads: &mut Vec<&'a str>,
    budget: &mut usize,
) -> Result<(), String> {
    let mut pending = vec![selections];
    while let Some(selections) = pending.pop() {
        for item in &selections.items {
            *budget = budget
                .checked_sub(1)
                .ok_or("GraphQL fragment analysis exceeds 10000 selections")?;
            match item {
                ast::Selection::FragmentSpread(spread) => spreads.push(&spread.fragment_name),
                ast::Selection::InlineFragment(fragment) => pending.push(&fragment.selection_set),
                ast::Selection::Field(field) => pending.push(&field.selection_set),
            }
        }
    }
    Ok(())
}

fn index(document: &Parsed) -> Result<Index<'_, 'static>, String> {
    if document.definitions.len() > 1000 {
        return Err("GraphQL document exceeds 1000 operations and fragments".into());
    }
    let mut names = BTreeSet::new();
    let mut operations = Vec::new();
    let mut fragments = BTreeMap::new();
    for definition in &document.definitions {
        match definition {
            ast::Definition::Operation(operation) => {
                if let Some(name) = view(operation).name {
                    if !names.insert(name) {
                        return Err(format!(
                            "GraphQL operation {name} is declared more than once"
                        ));
                    }
                }
                operations.push(operation);
            }
            ast::Definition::Fragment(fragment) => {
                if fragments.insert(fragment.name.as_str(), fragment).is_some() {
                    return Err(format!(
                        "GraphQL fragment {} is declared more than once",
                        fragment.name
                    ));
                }
            }
        }
    }
    if operations.is_empty() {
        return Err("GraphQL document has no operation".into());
    }
    if operations.len() > 1
        && operations
            .iter()
            .any(|operation| view(operation).name.is_none())
    {
        return Err(
            "An anonymous GraphQL operation must be the only operation in its document".into(),
        );
    }
    Ok(Index {
        variable_directives: &document.variable_directives,
        operations,
        fragments,
    })
}

struct OperationView<'a, 'doc> {
    name: Option<&'a str>,
    kind: &'static str,
    variables: &'a [Variable<'doc>],
    directives: &'a [ast::Directive<'doc, String>],
    selections: &'a SelectionSet<'doc>,
}

fn view<'a, 'doc>(operation: &'a Operation<'doc>) -> OperationView<'a, 'doc> {
    match operation {
        Operation::SelectionSet(selections) => OperationView {
            name: None,
            kind: "query",
            variables: &[],
            directives: &[],
            selections,
        },
        Operation::Query(operation) => OperationView {
            name: operation.name.as_deref(),
            kind: "query",
            variables: &operation.variable_definitions,
            directives: &operation.directives,
            selections: &operation.selection_set,
        },
        Operation::Mutation(operation) => OperationView {
            name: operation.name.as_deref(),
            kind: "mutation",
            variables: &operation.variable_definitions,
            directives: &operation.directives,
            selections: &operation.selection_set,
        },
        Operation::Subscription(operation) => OperationView {
            name: operation.name.as_deref(),
            kind: "subscription",
            variables: &operation.variable_definitions,
            directives: &operation.directives,
            selections: &operation.selection_set,
        },
    }
}

fn selected<'a, 'doc>(
    index: &Index<'a, 'doc>,
    name: Option<&str>,
) -> Result<OperationView<'a, 'doc>, String> {
    if let Some(name) = name {
        return index
            .operations
            .iter()
            .map(|operation| view(operation))
            .find(|operation| operation.name == Some(name))
            .ok_or_else(|| format!("GraphQL operation {name} was not found"));
    }
    if index.operations.len() == 1 {
        return Ok(view(index.operations[0]));
    }
    Err("Select a named GraphQL operation when the document has multiple operations".into())
}

fn check_variables(
    schema: Option<&Schema>,
    operation: &OperationView<'_, '_>,
    values: &Map<String, Value>,
) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for variable in operation.variables {
        let name = variable.name.as_str();
        if !names.insert(name) {
            return Err(format!(
                "GraphQL variable ${name} is declared more than once"
            ));
        }
        if let Some(schema) = schema {
            let kind = named_type(&variable.var_type);
            if !schema
                .type_info(kind)
                .is_some_and(|info| matches!(info.kind, Kind::Scalar | Kind::Enum | Kind::Input))
            {
                return Err(format!(
                    "GraphQL variable ${name} uses unknown or incompatible input type {kind}"
                ));
            }
        }
        if let Some(value) = &variable.default_value {
            if !valid_input(schema, &variable.var_type, value, None, false, 0) {
                return Err(format!(
                    "GraphQL default for variable ${name} must match {}",
                    variable.var_type
                ));
            }
        }
        match values.get(name) {
            Some(value) if !valid_variable(schema, &variable.var_type, value, 0) => {
                return Err(format!(
                    "GraphQL variable ${name} must match {}",
                    variable.var_type
                ));
            }
            None if variable.default_value.is_none() && is_required(&variable.var_type) => {
                return Err(format!("GraphQL variable ${name} is required"));
            }
            _ => {}
        }
    }
    Ok(())
}

struct VariableInputs<'a, 'doc> {
    definitions: &'a [Variable<'doc>],
    values: &'a Map<String, Value>,
}

fn valid_input(
    schema: Option<&Schema>,
    kind: &ast::Type<'_, String>,
    value: &ast::Value<'_, String>,
    variables: Option<&VariableInputs<'_, '_>>,
    location_default: bool,
    depth: usize,
) -> bool {
    use ast::{Type, Value as Input};
    if depth >= 64 {
        return false;
    }
    let nested = |kind, value, has_default| {
        valid_input(schema, kind, value, variables, has_default, depth + 1)
    };
    if let Input::Variable(name) = value {
        return variables.is_some_and(|variables| {
            variables.definitions.iter().any(|variable| {
                if variable.name != *name {
                    return false;
                }
                if is_required(kind) {
                    let is_null = variables.values.get(name).map_or_else(
                        || {
                            variable
                                .default_value
                                .as_ref()
                                .is_some_and(|value| *value == Input::Null)
                        },
                        Value::is_null,
                    );
                    if is_null {
                        return false;
                    }
                }
                let nonnull_default = variable
                    .default_value
                    .as_ref()
                    .is_some_and(|value| *value != Input::Null);
                let expected = match kind {
                    Type::NonNullType(inner)
                        if !is_required(&variable.var_type)
                            && (nonnull_default || location_default) =>
                    {
                        inner
                    }
                    _ => kind,
                };
                compatible_type(&variable.var_type, expected)
            })
        });
    }
    match (kind, value) {
        (Type::NonNullType(inner), value) => *value != Input::Null && nested(inner, value, false),
        (_, Input::Null) => true,
        (Type::ListType(inner), Input::List(values)) => {
            values.iter().all(|value| nested(inner, value, false))
        }
        (Type::ListType(inner), value) => nested(inner, value, false),
        (Type::NamedType(name), value) => match name.as_str() {
            "Boolean" => matches!(value, Input::Boolean(_)),
            "Float" => matches!(value, Input::Float(_) | Input::Int(_)),
            "Int" => {
                matches!(value, Input::Int(value) if value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()))
            }
            "String" => matches!(value, Input::String(_)),
            "ID" => matches!(value, Input::String(_) | Input::Int(_)),
            name => match schema.and_then(|schema| schema.type_info(name)) {
                Some(info) if info.kind == Kind::Enum => {
                    matches!(value, Input::Enum(value) if info.values.iter().any(|(name, _)| name == value))
                }
                Some(info) if info.kind == Kind::Input => {
                    matches!(value, Input::Object(values) if values
                    .keys()
                    .all(|key| info.inputs.iter().any(|field| &field.name == key))
                    && (!info.one_of || values.len() == 1 && values.values().all(|value| match value {
                        Input::Null => false,
                        Input::Variable(name) => variables.is_some_and(|variables| variables.definitions.iter().any(|variable| variable.name == *name && is_required(&variable.var_type))),
                        _ => true,
                    }))
                    && info.inputs.iter().all(|field| match values.get(&field.name) {
                            Some(value) => valid_input(schema, &field.value_type, value, variables, field.default_value.is_some(), depth + 1),
                        None => field.default_value.is_some() || !is_required(&field.value_type),
                    }))
                }
                _ => true,
            },
        },
    }
}

fn compatible_type(actual: &ast::Type<'_, String>, expected: &ast::Type<'_, String>) -> bool {
    use ast::Type::{ListType, NamedType, NonNullType};
    match (actual, expected) {
        (NonNullType(actual), NonNullType(expected)) | (ListType(actual), ListType(expected)) => {
            compatible_type(actual, expected)
        }
        (NonNullType(actual), expected) => compatible_type(actual, expected),
        (NamedType(actual), NamedType(expected)) => actual == expected,
        _ => false,
    }
}

fn named_type<'a>(kind: &'a ast::Type<'_, String>) -> &'a str {
    match kind {
        ast::Type::NamedType(name) => name,
        ast::Type::ListType(element) | ast::Type::NonNullType(element) => named_type(element),
    }
}

fn is_required(kind: &ast::Type<'_, String>) -> bool {
    matches!(kind, ast::Type::NonNullType(_))
}

fn valid_variable(
    schema: Option<&Schema>,
    kind: &ast::Type<'_, String>,
    value: &Value,
    depth: usize,
) -> bool {
    if depth >= 64 {
        return false;
    }
    match kind {
        ast::Type::NonNullType(inner) => {
            !value.is_null() && valid_variable(schema, inner, value, depth + 1)
        }
        _ if value.is_null() => true,
        ast::Type::ListType(inner) => value.as_array().map_or_else(
            || valid_variable(schema, inner, value, depth + 1),
            |values| {
                values
                    .iter()
                    .all(|value| valid_variable(schema, inner, value, depth + 1))
            },
        ),
        ast::Type::NamedType(name) => match name.as_str() {
            "Boolean" => value.is_boolean(),
            "Float" => value.is_number(),
            "Int" => value
                .as_i64()
                .is_some_and(|value| i32::try_from(value).is_ok()),
            "String" => value.is_string(),
            "ID" => value.is_string() || value.is_i64() || value.is_u64(),
            name => match schema.and_then(|schema| schema.type_info(name)) {
                Some(info) if info.kind == Kind::Enum => value
                    .as_str()
                    .is_some_and(|value| info.values.iter().any(|(name, _)| name == value)),
                Some(info) if info.kind == Kind::Input => value.as_object().is_some_and(|values| {
                    (!info.one_of
                        || values.len() == 1 && values.values().all(|value| !value.is_null()))
                        && values
                            .keys()
                            .all(|key| info.inputs.iter().any(|field| &field.name == key))
                        && info
                            .inputs
                            .iter()
                            .all(|field| match values.get(&field.name) {
                                Some(value) => {
                                    valid_variable(schema, &field.value_type, value, depth + 1)
                                }
                                None => {
                                    field.default_value.is_some() || !is_required(&field.value_type)
                                }
                            })
                }),
                _ => true,
            },
        },
    }
}

fn validate_selections<'doc>(
    schema: Option<&Schema>,
    index: &Index<'_, 'doc>,
    operation: &OperationView<'_, 'doc>,
    values: &Map<String, Value>,
) -> Result<(), String> {
    let parent = match schema {
        Some(schema) => Some(
            schema
                .root(operation.kind)
                .ok_or_else(|| format!("GraphQL schema has no {} root", operation.kind))?,
        ),
        None => None,
    };
    let mut check = Checker {
        schema,
        fragments: &index.fragments,
        variables: VariableInputs {
            definitions: operation.variables,
            values,
        },
        active: BTreeSet::new(),
        checked: BTreeSet::new(),
        used_variables: BTreeSet::new(),
        checked_spreads: BTreeSet::new(),
        overlap_budget: 100_000,
        selections: 0,
    };
    let location = match operation.kind {
        "query" => DirectiveLocation::Query,
        "mutation" => DirectiveLocation::Mutation,
        "subscription" => DirectiveLocation::Subscription,
        _ => unreachable!("OperationView has a known kind"),
    };
    for variable in operation.variables {
        if let Some(directives) = index.variable_directives.get(&variable.position) {
            check.directives(directives, DirectiveLocation::VariableDefinition)?;
        }
    }
    check.directives(operation.directives, location)?;
    check.walk(operation.selections, parent, 0)?;
    if let Some(unused) = operation
        .variables
        .iter()
        .find(|variable| !check.used_variables.contains(variable.name.as_str()))
    {
        return Err(format!(
            "GraphQL variable ${} is declared but not used",
            unused.name
        ));
    }
    MergeChecker {
        schema,
        fragments: &index.fragments,
        sets: BTreeSet::new(),
        pairs: BTreeSet::new(),
        budget: 100_000,
    }
    .walk(
        operation.selections,
        parent,
        operation.kind == "subscription",
    )
}

type Field<'doc> = ast::Field<'doc, String>;
type FieldPosition = (usize, usize);
type FieldGroups<'a, 'doc> = BTreeMap<&'a str, Vec<ScopedField<'a, 'doc>>>;

#[derive(Clone, Copy)]
struct ScopedField<'a, 'doc> {
    field: &'a Field<'doc>,
    parent: Option<&'a str>,
}

impl ScopedField<'_, '_> {
    fn position(self) -> FieldPosition {
        (self.field.position.line, self.field.position.column)
    }
}

struct MergeChecker<'a, 'doc> {
    schema: Option<&'a Schema>,
    fragments: &'a BTreeMap<&'a str, &'a Fragment<'doc>>,
    sets: BTreeSet<((usize, usize), Option<&'a str>)>,
    pairs: BTreeSet<(FieldPosition, FieldPosition, bool)>,
    budget: usize,
}

impl<'a, 'doc> MergeChecker<'a, 'doc> {
    fn charge(&mut self) -> Result<(), String> {
        self.charge_by(1)
    }

    fn charge_by(&mut self, count: usize) -> Result<(), String> {
        self.budget = self
            .budget
            .checked_sub(count)
            .ok_or("GraphQL response field merging exceeds its work limit")?;
        Ok(())
    }

    fn walk(
        &mut self,
        selection: &'a SelectionSet<'doc>,
        parent: Option<&'a str>,
        subscription_root: bool,
    ) -> Result<(), String> {
        let start = selection.span.0;
        if selection.items.is_empty() || !self.sets.insert(((start.line, start.column), parent)) {
            return Ok(());
        }
        let groups = self.collect(selection, parent)?;
        if subscription_root && groups.len() != 1 {
            return Err("A GraphQL subscription must select exactly one root field".into());
        }
        for (key, fields) in groups {
            for (index, field) in fields.iter().copied().enumerate() {
                if subscription_root && field.field.name.starts_with("__") {
                    return Err(
                        "GraphQL introspection is unavailable at the subscription root".into(),
                    );
                }
                if !field.field.selection_set.items.is_empty() {
                    self.walk(&field.field.selection_set, self.child_parent(field), false)?;
                }
                for other in fields[index + 1..].iter().copied() {
                    self.compare(key, field, other, false)?;
                }
            }
        }
        Ok(())
    }

    fn collect(
        &mut self,
        selection: &'a SelectionSet<'doc>,
        parent: Option<&'a str>,
    ) -> Result<FieldGroups<'a, 'doc>, String> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let mut pending = vec![(selection, parent)];
        let mut fragments = BTreeSet::new();
        while let Some((selection, parent)) = pending.pop() {
            for entry in &selection.items {
                self.charge()?;
                match entry {
                    ast::Selection::Field(field) => {
                        let key = field.alias.as_deref().unwrap_or(&field.name);
                        groups
                            .entry(key)
                            .or_default()
                            .push(ScopedField { field, parent });
                    }
                    ast::Selection::InlineFragment(fragment) => {
                        let condition = fragment
                            .type_condition
                            .as_ref()
                            .map(|ast::TypeCondition::On(name)| name.as_str());
                        pending.push((&fragment.selection_set, condition.or(parent)));
                    }
                    ast::Selection::FragmentSpread(spread)
                        if fragments.insert(spread.fragment_name.as_str()) =>
                    {
                        let fragment = self
                            .fragments
                            .get(spread.fragment_name.as_str())
                            .ok_or_else(|| {
                                format!("Unknown GraphQL fragment {}", spread.fragment_name)
                            })?;
                        let ast::TypeCondition::On(name) = &fragment.type_condition;
                        pending.push((&fragment.selection_set, Some(name)));
                    }
                    ast::Selection::FragmentSpread(_) => {}
                }
            }
        }
        Ok(groups)
    }

    fn field_type(&self, field: ScopedField<'a, 'doc>) -> Option<&'a schema::FieldType> {
        self.schema?
            .output_field(field.parent?, &field.field.name)
            .map(|item| &item.field_type)
    }

    fn child_parent(&self, field: ScopedField<'a, 'doc>) -> Option<&'a str> {
        self.field_type(field).map(schema::named_type)
    }

    fn compare(
        &mut self,
        key: &str,
        a: ScopedField<'a, 'doc>,
        b: ScopedField<'a, 'doc>,
        inherited_exclusivity: bool,
    ) -> Result<(), String> {
        self.charge()?;
        let exclusive = inherited_exclusivity
            || a.parent != b.parent
                && self.schema.is_none_or(|schema| {
                    [a.parent, b.parent].into_iter().all(|name| {
                        name.and_then(|name| schema.type_info(name))
                            .is_some_and(|info| info.kind == Kind::Object)
                    })
                });
        let (left, right) = (a.position(), b.position());
        if left == right
            || !self
                .pairs
                .insert((left.min(right), left.max(right), exclusive))
        {
            return Ok(());
        }
        if !exclusive {
            if a.field.name != b.field.name {
                return Err(format!(
                    "GraphQL response key {key:?} selects both {} and {}",
                    a.field.name, b.field.name
                ));
            }
            self.charge_by(a.field.arguments.len() + b.field.arguments.len())?;
            if !same_arguments(&a.field.arguments, &b.field.arguments) {
                return Err(format!(
                    "GraphQL response key {key:?} uses conflicting arguments"
                ));
            }
        }
        if let (Some(schema), Some(left), Some(right)) =
            (self.schema, self.field_type(a), self.field_type(b))
            && !same_response_shape(schema, left, right)
        {
            return Err(format!(
                "GraphQL response key {key:?} has incompatible types {left} and {right}"
            ));
        }
        if a.field.selection_set.items.is_empty() || b.field.selection_set.items.is_empty() {
            return Ok(());
        }
        let left = self.collect(&a.field.selection_set, self.child_parent(a))?;
        let right = self.collect(&b.field.selection_set, self.child_parent(b))?;
        for (key, fields) in left {
            if let Some(other) = right.get(key) {
                for field in fields {
                    for next in other.iter().copied() {
                        self.compare(key, field, next, exclusive)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn same_arguments<'doc>(
    a: &[(String, ast::Value<'doc, String>)],
    b: &[(String, ast::Value<'doc, String>)],
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a == b {
        return true;
    }
    let right: BTreeMap<_, _> = b
        .iter()
        .map(|(name, value)| (name.as_str(), value))
        .collect();
    a.iter()
        .all(|(name, value)| right.get(name.as_str()) == Some(&value))
}

fn same_response_shape(schema: &Schema, a: &schema::FieldType, b: &schema::FieldType) -> bool {
    use graphql_parser::schema::Type::{ListType, NamedType, NonNullType};
    match (a, b) {
        (NonNullType(left), NonNullType(right)) | (ListType(left), ListType(right)) => {
            same_response_shape(schema, left, right)
        }
        (NamedType(left), NamedType(right)) => {
            left == right
                || [left, right].into_iter().all(|name| {
                    schema
                        .type_info(name)
                        .is_some_and(|info| info.kind.composite())
                })
        }
        _ => false,
    }
}

struct Checker<'a, 'doc> {
    schema: Option<&'a Schema>,
    fragments: &'a BTreeMap<&'a str, &'a Fragment<'doc>>,
    variables: VariableInputs<'a, 'doc>,
    active: BTreeSet<String>,
    checked: BTreeSet<String>,
    used_variables: BTreeSet<String>,
    checked_spreads: BTreeSet<(String, String)>,
    overlap_budget: usize,
    selections: usize,
}

impl Checker<'_, '_> {
    fn walk(
        &mut self,
        selections: &SelectionSet<'_>,
        parent: Option<&str>,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 64 {
            return Err("GraphQL selection nesting exceeds 64 levels".into());
        }
        for selection in &selections.items {
            self.selections += 1;
            if self.selections > SELECTION_LIMIT {
                return Err("GraphQL operation exceeds 10000 selections".into());
            }
            match selection {
                ast::Selection::Field(field) => {
                    self.directives(&field.directives, DirectiveLocation::Field)?;
                    let mut arguments = BTreeSet::new();
                    for (name, value) in &field.arguments {
                        if !arguments.insert(name.as_str()) {
                            return Err(format!(
                                "GraphQL field {} repeats argument {name}",
                                field.name
                            ));
                        }
                        self.value(value)?;
                    }
                    let next = if let (Some(schema), Some(parent)) = (self.schema, parent) {
                        let selected =
                            schema.output_field(parent, &field.name).ok_or_else(|| {
                                format!("Unknown GraphQL field {parent}.{}", field.name)
                            })?;
                        for name in arguments {
                            if !selected
                                .arguments
                                .iter()
                                .any(|argument| argument.name == name)
                            {
                                return Err(format!(
                                    "Unknown argument {name} on GraphQL field {parent}.{}",
                                    field.name
                                ));
                            }
                        }
                        for argument in &selected.arguments {
                            if let Some((_, value)) = field
                                .arguments
                                .iter()
                                .find(|(name, _)| name == &argument.name)
                            {
                                if !valid_input(
                                    self.schema,
                                    &argument.value_type,
                                    value,
                                    Some(&self.variables),
                                    argument.default_value.is_some(),
                                    0,
                                ) {
                                    return Err(format!(
                                        "GraphQL argument {parent}.{}.{} must match {}",
                                        field.name, argument.name, argument.value_type
                                    ));
                                }
                                continue;
                            }
                            if is_required(&argument.value_type) && argument.default_value.is_none()
                            {
                                return Err(format!(
                                    "GraphQL field {parent}.{} requires argument {}",
                                    field.name, argument.name
                                ));
                            }
                        }
                        let child = schema::named_type(&selected.field_type);
                        let composite = schema
                            .type_info(child)
                            .ok_or_else(|| format!("Unknown GraphQL return type {child}"))?
                            .kind
                            .composite();
                        if composite == field.selection_set.items.is_empty() {
                            let expectation = if composite {
                                "requires subfields"
                            } else {
                                "cannot have subfields"
                            };
                            return Err(format!(
                                "GraphQL field {parent}.{} {expectation}",
                                field.name
                            ));
                        }
                        Some(child)
                    } else {
                        None
                    };
                    if !field.selection_set.items.is_empty() {
                        self.walk(&field.selection_set, next, depth + 1)?;
                    }
                }
                ast::Selection::InlineFragment(fragment) => {
                    self.directives(&fragment.directives, DirectiveLocation::InlineFragment)?;
                    let target = match &fragment.type_condition {
                        Some(ast::TypeCondition::On(name)) => {
                            self.check_spread(parent, name)?;
                            Some(name.as_str())
                        }
                        None => parent,
                    };
                    self.walk(&fragment.selection_set, target, depth + 1)?;
                }
                ast::Selection::FragmentSpread(spread) => {
                    self.directives(&spread.directives, DirectiveLocation::FragmentSpread)?;
                    let name = spread.fragment_name.as_str();
                    let fragment = *self
                        .fragments
                        .get(name)
                        .ok_or_else(|| format!("Unknown GraphQL fragment {name}"))?;
                    let ast::TypeCondition::On(target) = &fragment.type_condition;
                    self.check_spread(parent, target)?;
                    if self.checked.contains(name) {
                        continue;
                    }
                    if !self.active.insert(name.to_owned()) {
                        return Err(format!("GraphQL fragment cycle at {name}"));
                    }
                    self.directives(&fragment.directives, DirectiveLocation::FragmentDefinition)?;
                    self.walk(&fragment.selection_set, Some(target), depth + 1)?;
                    self.active.remove(name);
                    self.checked.insert(name.to_owned());
                }
            }
        }
        Ok(())
    }

    fn check_spread(&mut self, parent: Option<&str>, target: &str) -> Result<(), String> {
        let Some(schema) = self.schema else {
            return Ok(());
        };
        if !schema
            .type_info(target)
            .is_some_and(|info| info.kind.composite())
        {
            return Err(format!(
                "GraphQL fragment type {target} must be an object, interface, or union"
            ));
        }
        if let Some(parent) = parent
            && self.checked_spreads.insert((parent.into(), target.into()))
            && !schema.fragment_overlaps(parent, target, &mut self.overlap_budget)?
        {
            return Err(format!(
                "GraphQL fragment on {target} cannot apply to {parent}"
            ));
        }
        Ok(())
    }

    fn directives(
        &mut self,
        directives: &[ast::Directive<'_, String>],
        location: DirectiveLocation,
    ) -> Result<(), String> {
        let mut used = BTreeSet::new();
        for directive in directives {
            let builtin = matches!(directive.name.as_str(), "skip" | "include");
            let definition = match self.schema.filter(|_| !builtin) {
                Some(schema) => Some(
                    schema
                        .directive(&directive.name)
                        .ok_or_else(|| format!("Unknown GraphQL directive @{}", directive.name))?,
                ),
                None => None,
            };
            let allowed = if builtin {
                matches!(
                    location,
                    DirectiveLocation::Field
                        | DirectiveLocation::FragmentSpread
                        | DirectiveLocation::InlineFragment
                )
            } else {
                definition.is_none_or(|definition| definition.locations.contains(&location))
            };
            if !allowed {
                return Err(format!(
                    "GraphQL directive @{} is not allowed at {}",
                    directive.name,
                    location.as_str()
                ));
            }
            if (builtin || definition.is_some_and(|definition| !definition.repeatable))
                && !used.insert(directive.name.as_str())
            {
                return Err(format!(
                    "GraphQL directive @{} is not repeatable",
                    directive.name
                ));
            }
            let mut arguments = BTreeSet::new();
            for (name, value) in &directive.arguments {
                if !arguments.insert(name.as_str()) {
                    return Err(format!(
                        "GraphQL directive @{} repeats argument {name}",
                        directive.name
                    ));
                }
                self.value(value)?;
            }
            if builtin {
                let expected =
                    ast::Type::NonNullType(Box::new(ast::Type::NamedType("Boolean".to_owned())));
                if !matches!(&directive.arguments[..], [(name, value)] if name == "if" && valid_input(self.schema, &expected, value, Some(&self.variables), false, 0))
                {
                    return Err(format!(
                        "GraphQL directive @{} requires one if: Boolean! argument",
                        directive.name
                    ));
                }
            }
            if let Some(definition) = definition {
                for name in arguments {
                    if !definition
                        .arguments
                        .iter()
                        .any(|argument| argument.name == name)
                    {
                        return Err(format!(
                            "Unknown argument {name} on GraphQL directive @{}",
                            directive.name
                        ));
                    }
                }
                for argument in &definition.arguments {
                    if let Some((_, value)) = directive
                        .arguments
                        .iter()
                        .find(|(name, _)| name == &argument.name)
                    {
                        if !valid_input(
                            self.schema,
                            &argument.value_type,
                            value,
                            Some(&self.variables),
                            argument.default_value.is_some(),
                            0,
                        ) {
                            return Err(format!(
                                "GraphQL directive @{}.{} must match {}",
                                directive.name, argument.name, argument.value_type
                            ));
                        }
                    } else if is_required(&argument.value_type) && argument.default_value.is_none()
                    {
                        return Err(format!(
                            "GraphQL directive @{} requires argument {}",
                            directive.name, argument.name
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn value(&mut self, value: &ast::Value<'_, String>) -> Result<(), String> {
        match value {
            ast::Value::Variable(name)
                if !self
                    .variables
                    .definitions
                    .iter()
                    .any(|variable| &variable.name == name) =>
            {
                return Err(format!("GraphQL variable ${name} is not declared"));
            }
            ast::Value::Variable(name) => {
                self.used_variables.insert(name.clone());
            }
            ast::Value::List(items) => {
                for item in items {
                    self.value(item)?;
                }
            }
            ast::Value::Object(items) => {
                for item in items.values() {
                    self.value(item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
