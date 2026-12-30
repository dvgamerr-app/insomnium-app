use std::collections::{HashMap, HashSet};

use sxd_document::{
    Package, QName,
    dom::{ChildOfElement, Element},
    parser,
};
use url::Url;

use crate::model::Request;

const WSDL: &str = "http://schemas.xmlsoap.org/wsdl/";
const WSDL_BUNDLE: &str = "urn:insomnium:wsdl-bundle:1";
const SOAP11: &str = "http://schemas.xmlsoap.org/wsdl/soap/";
const SOAP12: &str = "http://schemas.xmlsoap.org/wsdl/soap12/";
const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const MAX_REQUESTS: usize = 100;
const MAX_SAMPLE: usize = 256 * 1024;
const MAX_SAMPLE_TOTAL: usize = 1024 * 1024;
const MAX_SAMPLE_DEPTH: usize = 40;
const MAX_ITEMS: usize = 64;
const SOAP11_ENCODING: &str = "http://schemas.xmlsoap.org/soap/encoding/";
const SOAP12_ENCODING: &str = "http://www.w3.org/2003/05/soap-encoding";
const MAX_DOCUMENT: usize = 1024 * 1024;
const MAX_ASSETS: usize = 32;
const MAX_ASSET_DEPTH: usize = 16;
const MAX_REDEFINITIONS: usize = 128;
const MAX_BUNDLED_SCHEMAS: usize = 256;

pub fn bundle(source: &str, selected: Vec<(String, String)>) -> Result<String, String> {
    if selected.len() > MAX_ASSETS {
        return Err("Select up to 32 WSDL or XSD reference files".into());
    }
    let mut remaining = 8 * MAX_DOCUMENT;
    let mut packages = Vec::with_capacity(selected.len());
    let mut names = HashSet::new();
    for (name, text) in &selected {
        asset_name(name)?;
        if !names.insert(name.to_ascii_lowercase()) {
            return Err("Selected WSDL or XSD filenames are ambiguous".into());
        }
        remaining = remaining
            .checked_sub(text.len())
            .ok_or("WSDL and XSD references exceed 8 MiB")?;
        packages.push((name.as_str(), parse_xml(text)?));
    }
    let source = parse_xml(source)?;
    let root = xml_root(&source)?;
    if !named(root, WSDL, "definitions") {
        return Err("Expected WSDL 1.1 definitions for the primary document".into());
    }
    validate_xml(root, true)?;
    let mut assets = Assets::default();
    for (name, package) in &packages {
        let root = xml_root(package)?;
        if !named(root, WSDL, "definitions") && !named(root, XSD, "schema") {
            return Err(
                "Selected reference must contain WSDL 1.1 definitions or an XSD schema".into(),
            );
        }
        validate_xml(root, true)?;
        assets.selected.insert(name, root);
    }
    assets.wsdl(root)?;

    let mut output = String::new();
    let close = bundle_start(&mut output, root, None, None)?;
    bundle_write(&mut output, ">\n")?;
    for documentation in children(root, WSDL, "documentation") {
        bundle_element(&mut output, documentation, Some(root), None)?;
        bundle_write(&mut output, "\n")?;
    }
    if !assets.schemas.is_empty() {
        bundle_write(&mut output, &format!("<types xmlns=\"{WSDL}\">\n"))?;
        for schema in &assets.schemas {
            assets.write_schema(&mut output, schema)?;
            bundle_write(&mut output, "\n")?;
        }
        bundle_write(&mut output, "</types>\n")?;
    }
    for document in assets.definitions {
        let namespace = wsdl_namespace(document);
        let foreign = namespace != wsdl_namespace(root);
        if foreign {
            bundle_write(
                &mut output,
                &format!(
                    "<bundle:definitions xmlns:bundle=\"{WSDL_BUNDLE}\" targetNamespace=\"{}\">\n",
                    escape_xml(namespace)
                ),
            )?;
        }
        for item in document
            .children()
            .into_iter()
            .filter_map(|child| child.element())
            .filter(|item| {
                !["documentation", "types", "import"]
                    .into_iter()
                    .any(|local| named(*item, WSDL, local))
                    && !named(*item, WSDL_BUNDLE, "definitions")
            })
        {
            bundle_element(&mut output, item, None, None)?;
            bundle_write(&mut output, "\n")?;
        }
        if foreign {
            bundle_write(&mut output, "</bundle:definitions>\n")?;
        }
    }
    bundle_write(&mut output, &format!("</{close}>"))?;
    let document = parse_xml(&output)?;
    let root = xml_root(&document)?;
    validate_xml(root, false)?;
    Schemas::new(root)?;
    WsdlDefinitions::new(root)?;
    Ok(output)
}

fn parse_xml(text: &str) -> Result<Package, String> {
    if text.len() > MAX_DOCUMENT {
        return Err("WSDL or XSD document exceeds 1 MiB".into());
    }
    if text.contains("<!DOCTYPE") || text.contains("<!ENTITY") {
        return Err("WSDL and XSD document types and entities are unsupported".into());
    }
    let text = text.trim_start_matches('\u{feff}');
    let namespaces = roxmltree::Document::parse(text)
        .map_err(|error| format!("Invalid WSDL or XSD XML: {error}"))?;
    let package =
        parser::parse(text).map_err(|error| format!("Invalid WSDL or XSD XML: {error}"))?;
    // sxd discards default namespace declarations on explicitly prefixed elements.
    let mut pending = vec![xml_root(&package)?];
    for source in namespaces.descendants().filter(roxmltree::Node::is_element) {
        let node = pending.pop().ok_or("WSDL XML namespace tree differs")?;
        let name = source.tag_name();
        node.set_name(QName::with_namespace_uri(name.namespace(), name.name()));
        node.set_default_namespace_uri(Some(source.lookup_namespace_uri(None).unwrap_or_default()));
        pending.extend(
            node.children()
                .into_iter()
                .rev()
                .filter_map(|child| child.element()),
        );
    }
    if !pending.is_empty() {
        return Err("WSDL XML namespace tree differs".into());
    }
    Ok(package)
}

fn xml_root(document: &Package) -> Result<Element<'_>, String> {
    document
        .as_document()
        .root()
        .children()
        .into_iter()
        .find_map(|node| node.element())
        .ok_or_else(|| "WSDL or XSD document has no root element".into())
}

fn asset_name(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.contains(['/', '\\', ':', '?', '#', '%'])
        || name.chars().any(char::is_control)
    {
        return Err("WSDL and XSD references must use an explicitly selected filename".into());
    }
    Ok(name)
}

#[derive(Default)]
struct Assets<'a> {
    selected: HashMap<&'a str, Element<'a>>,
    active: HashSet<&'a str>,
    loaded: HashSet<(&'a str, &'a str)>,
    definitions: Vec<Element<'a>>,
    schema_visits: HashSet<(&'a str, &'a str, Vec<Element<'a>>)>,
    schemas: Vec<SchemaAsset<'a>>,
    redefinitions: Vec<Redefinition<'a>>,
}

#[derive(PartialEq, Eq)]
struct SchemaAsset<'a> {
    root: Element<'a>,
    adopted: Option<&'a str>,
    overrides: Vec<(Element<'a>, Element<'a>)>,
    suppressed: Vec<Element<'a>>,
}

struct Redefinition<'a> {
    namespace: &'a str,
    original: Element<'a>,
    reference: Option<(Element<'a>, &'static str)>,
    alias: String,
}

impl<'a> Assets<'a> {
    fn resolve(
        &self,
        owner: Element<'a>,
        attribute: &str,
    ) -> Result<(&'a str, Element<'a>), String> {
        let location = owner
            .attribute_value(attribute)
            .ok_or("WSDL or XSD reference has no location")?;
        let name = asset_name(location.strip_prefix("./").unwrap_or(location))?;
        let asset = *self
            .selected
            .get(name)
            .ok_or_else(|| format!("Select the WSDL or XSD reference file {name}"))?;
        Ok((name, asset))
    }

    fn visit(
        &mut self,
        name: &'a str,
        namespace: &'a str,
        walk: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.active.contains(name) {
            return Err("Cyclic WSDL or XSD asset reference".into());
        }
        if self.active.len() >= MAX_ASSET_DEPTH {
            return Err("WSDL or XSD references exceed the depth limit".into());
        }
        if self.loaded.insert((name, namespace)) {
            self.active.insert(name);
            walk(self)?;
            self.active.remove(name);
        }
        Ok(())
    }

    fn wsdl(&mut self, root: Element<'a>) -> Result<(), String> {
        for import in children(root, WSDL, "import") {
            let imported = import
                .attribute_value("namespace")
                .ok_or("WSDL import requires a namespace")?;
            let (name, asset) = self.resolve(import, "location")?;
            if !named(asset, WSDL, "definitions") || wsdl_namespace(asset) != imported {
                return Err("Selected WSDL does not match the import namespace".into());
            }
            self.visit(name, imported, |assets| assets.wsdl(asset))?;
        }
        for types in children(root, WSDL, "types") {
            for schema in children(types, XSD, "schema") {
                self.schema(
                    schema,
                    schema
                        .attribute_value("targetNamespace")
                        .unwrap_or_default(),
                    &[],
                )?;
            }
        }
        self.definitions
            .extend(children(root, WSDL_BUNDLE, "definitions"));
        self.definitions.push(root);
        Ok(())
    }

    fn schema(
        &mut self,
        root: Element<'a>,
        namespace: &'a str,
        overrides: &[Element<'a>],
    ) -> Result<(), String> {
        for reference in schema_children(root) {
            let redefine = named(reference, XSD, "redefine");
            let overriding = named(reference, XSD, "override");
            let include = named(reference, XSD, "include") || redefine || overriding;
            if !include
                && !(named(reference, XSD, "import")
                    && reference.attribute_value("schemaLocation").is_some())
            {
                continue;
            }
            let (name, asset) = self.resolve(reference, "schemaLocation")?;
            let declared = asset.attribute_value("targetNamespace");
            let expected = if include {
                namespace
            } else {
                reference.attribute_value("namespace").unwrap_or_default()
            };
            if !named(asset, XSD, "schema")
                || (include && declared.is_some_and(|value| value != expected))
                || (!include && (declared.unwrap_or_default() != expected || expected == namespace))
            {
                return Err("Selected XSD does not match its reference namespace".into());
            }
            let owned;
            let overrides = if overriding {
                owned = combine_overrides(reference, overrides)?;
                &owned
            } else if include {
                overrides
            } else {
                &[]
            };
            if self.active.contains(name) {
                return Err("Cyclic WSDL or XSD asset reference".into());
            }
            if self.active.len() >= MAX_ASSET_DEPTH
                || self.schema_visits.len() >= MAX_BUNDLED_SCHEMAS
            {
                return Err("WSDL or XSD references exceed the expansion limit".into());
            }
            if self
                .schema_visits
                .insert((name, expected, overrides.to_vec()))
            {
                self.active.insert(name);
                self.schema(asset, expected, overrides)?;
                self.active.remove(name);
            }
            if redefine {
                self.redefine(reference, asset, namespace, overrides)?;
            }
        }
        let adopted = (!namespace.is_empty() && root.attribute_value("targetNamespace").is_none())
            .then_some(namespace);
        let suppressed = schema_children(root)
            .filter(|node| named(*node, XSD, "redefine"))
            .flat_map(schema_children)
            .filter(|node| {
                override_key(*node).is_some_and(|key| {
                    overrides
                        .iter()
                        .any(|item| override_key(*item) == Some(key))
                })
            })
            .collect();
        let overrides = schema_children(root)
            .filter_map(|node| {
                let key = override_key(node)?;
                let replacement = overrides
                    .iter()
                    .find(|item| override_key(**item) == Some(key))?;
                Some((node, *replacement))
            })
            .collect();
        let asset = SchemaAsset {
            root,
            adopted,
            overrides,
            suppressed,
        };
        if let Some(existing) = self
            .schemas
            .iter()
            .find(|existing| existing.root == asset.root && existing.adopted == asset.adopted)
        {
            if existing != &asset {
                return Err("Conflicting XSD override variants in the selected references".into());
            }
        } else {
            if self.schemas.len() >= MAX_BUNDLED_SCHEMAS {
                return Err("Bundled WSDL exceeds the inline schema limit".into());
            }
            self.schemas.push(asset);
        }
        Ok(())
    }

    fn redefine(
        &mut self,
        directive: Element<'a>,
        asset: Element<'a>,
        namespace: &'a str,
        overrides: &[Element<'a>],
    ) -> Result<(), String> {
        let mut names = HashSet::new();
        for replacement in schema_children(directive) {
            let kind = replacement.name().local_part();
            if kind == "annotation" {
                continue;
            }
            if !matches!(
                kind,
                "simpleType" | "complexType" | "group" | "attributeGroup"
            ) {
                return Err("Unsupported XSD redefine declaration".into());
            }
            let name = replacement
                .attribute_value("name")
                .ok_or("Unnamed XSD redefine declaration")?;
            xml_name(name)?;
            if !names.insert((kind, name)) || self.redefinitions.len() >= MAX_REDEFINITIONS {
                return Err("Duplicate or excessive XSD redefinitions".into());
            }
            let original = self
                .find_redefined(asset, kind, name, &mut HashSet::new())?
                .ok_or_else(|| {
                    format!("XSD redefine has no original {kind} {name} in its selected references")
                })?;
            let reference = redefine_reference(replacement, namespace, kind, name)?;
            if overrides
                .iter()
                .any(|item| override_key(*item) == Some((kind, name)))
            {
                continue;
            }
            if self
                .redefinitions
                .iter()
                .any(|edit| edit.namespace == namespace && edit.original == original)
            {
                return Err(format!("Conflicting XSD redefinitions of {kind} {name}"));
            }
            let alias = format!("_insomnium_redefined_{}", self.redefinitions.len());
            self.redefinitions.push(Redefinition {
                namespace,
                original,
                reference,
                alias,
            });
        }
        Ok(())
    }

    fn find_redefined(
        &self,
        schema: Element<'a>,
        kind: &str,
        name: &str,
        visited: &mut HashSet<Element<'a>>,
    ) -> Result<Option<Element<'a>>, String> {
        if !visited.insert(schema) {
            return Ok(None);
        }
        if visited.len() > MAX_ASSETS {
            return Err("XSD redefine exceeds the reference graph limit".into());
        }
        let matches = |node: Element<'a>| {
            named(node, XSD, kind) && node.attribute_value("name") == Some(name)
        };
        let mut original = None;
        for node in schema_children(schema) {
            let candidate = if matches(node) {
                Some(node)
            } else if matches!(node.name().local_part(), "include" | "redefine") {
                let replacement = schema_children(node).find(|child| matches(*child));
                let (_, asset) = self.resolve(node, "schemaLocation")?;
                if replacement.is_some() {
                    replacement
                } else {
                    self.find_redefined(asset, kind, name, visited)?
                }
            } else {
                None
            };
            if let Some(candidate) = candidate {
                if original.is_some_and(|other| other != candidate) {
                    return Err(format!("Ambiguous XSD redefine original {kind} {name}"));
                }
                original = Some(candidate);
            }
        }
        Ok(original)
    }

    fn write_schema(&self, output: &mut String, schema: &SchemaAsset<'a>) -> Result<(), String> {
        let namespace = schema
            .adopted
            .or_else(|| schema.root.attribute_value("targetNamespace"))
            .unwrap_or_default();
        bundle_node(
            output,
            schema.root,
            None,
            schema.adopted,
            Some((
                &self.redefinitions,
                namespace,
                &schema.overrides,
                &schema.suppressed,
            )),
        )
    }
}

fn override_key(node: Element<'_>) -> Option<(&str, &str)> {
    let kind = node.name().local_part();
    matches!(
        kind,
        "simpleType"
            | "complexType"
            | "element"
            | "attribute"
            | "group"
            | "attributeGroup"
            | "notation"
    )
    .then_some((kind, node.attribute_value("name")?))
}

fn combine_overrides<'a>(
    directive: Element<'a>,
    inherited: &[Element<'a>],
) -> Result<Vec<Element<'a>>, String> {
    let mut effective = inherited.to_vec();
    let mut declared = HashSet::new();
    for replacement in schema_children(directive).filter(|node| !named(*node, XSD, "annotation")) {
        let key =
            override_key(replacement).ok_or("Unsupported or unnamed XSD override declaration")?;
        xml_name(key.1)?;
        if !declared.insert(key) || declared.len() > MAX_REDEFINITIONS {
            return Err("Duplicate or excessive XSD override declarations".into());
        }
        if !inherited
            .iter()
            .any(|node| override_key(*node) == Some(key))
        {
            if effective.len() == MAX_REDEFINITIONS {
                return Err("XSD override chain exceeds the declaration limit".into());
            }
            effective.push(replacement);
        }
    }
    Ok(effective)
}

fn bundle_write(output: &mut String, text: &str) -> Result<(), String> {
    if output.len() + text.len() > MAX_DOCUMENT {
        return Err("Bundled WSDL exceeds 1 MiB".into());
    }
    output.push_str(text);
    Ok(())
}

fn bundle_start(
    output: &mut String,
    node: Element<'_>,
    parent: Option<Element<'_>>,
    adopted_namespace: Option<&str>,
) -> Result<String, String> {
    bundle_open(output, node, parent, adopted_namespace, None)
}

type SchemaEdits<'a, 'e> = Option<(
    &'e [Redefinition<'a>],
    &'a str,
    &'e [(Element<'a>, Element<'a>)],
    &'e [Element<'a>],
)>;

fn bundle_open<'a>(
    output: &mut String,
    node: Element<'a>,
    parent: Option<Element<'a>>,
    adopted_namespace: Option<&str>,
    edits: SchemaEdits<'a, '_>,
) -> Result<String, String> {
    let local = node.name().local_part();
    let tag = node
        .preferred_prefix()
        .map_or_else(|| local.to_owned(), |prefix| format!("{prefix}:{local}"));
    bundle_write(output, &format!("<{tag}"))?;
    let namespace = bundle_default_namespace(node);
    if parent.is_none_or(|parent| bundle_default_namespace(parent) != namespace) {
        bundle_write(output, &format!(" xmlns=\"{}\"", escape_xml(namespace)))?;
    }
    let mut namespaces = node.namespaces_in_scope();
    namespaces.sort_by_key(|namespace| namespace.prefix());
    for namespace in namespaces {
        if !matches!(namespace.prefix(), "" | "xml")
            && parent.and_then(|parent| parent.namespace_uri_for_prefix(namespace.prefix()))
                != Some(namespace.uri())
        {
            bundle_write(
                output,
                &format!(
                    " xmlns:{}=\"{}\"",
                    namespace.prefix(),
                    escape_xml(namespace.uri())
                ),
            )?;
        }
    }
    if let Some(namespace) = adopted_namespace {
        bundle_write(
            output,
            &format!(" targetNamespace=\"{}\"", escape_xml(namespace)),
        )?;
    }
    let (rename, replacement) = edits.map_or((None, None), |(edits, namespace, _, _)| {
        let mut rename = None;
        let mut replacement = None;
        for edit in edits.iter().filter(|edit| edit.namespace == namespace) {
            if node == edit.original {
                rename = Some(edit.alias.as_str());
            }
            if let Some((reference, attribute)) = edit.reference
                && node == reference
            {
                replacement = Some((attribute, edit.alias.as_str(), namespace));
            }
        }
        (rename, replacement)
    });
    let patched = if let Some((attribute, alias, namespace)) = replacement {
        let value = if namespace.is_empty() {
            alias.to_owned()
        } else {
            let prefix = (0..=MAX_REDEFINITIONS)
                .map(|index| format!("insomnium_xsd{index}"))
                .find(|prefix| node.namespace_uri_for_prefix(prefix).is_none())
                .ok_or("No available namespace prefix for XSD redefine")?;
            bundle_write(
                output,
                &format!(" xmlns:{prefix}=\"{}\"", escape_xml(namespace)),
            )?;
            format!("{prefix}:{alias}")
        };
        Some((attribute, value))
    } else {
        None
    };
    for attribute in node.attributes() {
        let local = attribute.name().local_part();
        if local == "schemaLocation"
            && attribute.name().namespace_uri().is_none()
            && named(node, XSD, "import")
        {
            continue;
        }
        let name = attribute
            .preferred_prefix()
            .map_or_else(|| local.to_owned(), |prefix| format!("{prefix}:{local}"));
        let mut value = attribute.value();
        if attribute.name().namespace_uri().is_none() {
            if local == "name"
                && let Some(alias) = rename
            {
                value = alias;
            }
            if let Some((target, alias)) = &patched
                && local == *target
            {
                value = alias;
            }
        }
        bundle_write(output, &format!(" {name}=\"{}\"", escape_xml(value)))?;
    }
    Ok(tag)
}

fn bundle_default_namespace<'a>(node: Element<'a>) -> &'a str {
    if node.preferred_prefix().is_none() {
        node.name().namespace_uri().unwrap_or_default()
    } else {
        node.recursive_default_namespace_uri().unwrap_or_default()
    }
}

fn bundle_element(
    output: &mut String,
    node: Element<'_>,
    parent: Option<Element<'_>>,
    adopted_namespace: Option<&str>,
) -> Result<(), String> {
    bundle_node(output, node, parent, adopted_namespace, None)
}

fn bundle_node<'a>(
    output: &mut String,
    node: Element<'a>,
    parent: Option<Element<'a>>,
    adopted_namespace: Option<&str>,
    edits: SchemaEdits<'a, '_>,
) -> Result<(), String> {
    if let Some((_, _, _, suppressed)) = edits
        && suppressed.contains(&node)
    {
        return Ok(());
    }
    if let Some((_, _, overrides, _)) = edits
        && let Some((_, replacement)) = overrides.iter().find(|(original, _)| *original == node)
    {
        return bundle_node(output, *replacement, None, None, edits);
    }
    if named(node, XSD, "include") || named(node, XSD, "override") {
        return Ok(());
    }
    if named(node, XSD, "redefine") {
        for replacement in schema_children(node) {
            bundle_node(output, replacement, parent, None, edits)?;
        }
        return Ok(());
    }
    let tag = bundle_open(output, node, parent, adopted_namespace, edits)?;
    let children = node.children();
    if children.is_empty() {
        return bundle_write(output, "/>");
    }
    bundle_write(output, ">")?;
    for child in children {
        match child {
            ChildOfElement::Element(child) => bundle_node(output, child, Some(node), None, edits)?,
            ChildOfElement::Text(text) => bundle_write(output, &escape_xml(text.text()))?,
            ChildOfElement::Comment(comment) => {
                bundle_write(output, &format!("<!--{}-->", comment.text()))?
            }
            ChildOfElement::ProcessingInstruction(_) => {}
        }
    }
    bundle_write(output, &format!("</{tag}>"))
}

pub fn import(text: &str) -> Result<Vec<Request>, String> {
    let document = parse_xml(text)?;
    let root = xml_root(&document)?;
    if !named(root, WSDL, "definitions") {
        return Err("Expected inline WSDL 1.1 definitions".into());
    }
    validate_xml(root, false)?;
    let definitions = WsdlDefinitions::new(root)?;
    let schemas = Schemas::new(root)?;
    let mut requests = Vec::new();
    let mut generated = 0;
    let mut visited = HashSet::new();

    for &(service, service_target) in &definitions.services {
        for port in children(service, WSDL, "port") {
            let Some((soap, address)) = [SOAP11, SOAP12].into_iter().find_map(|soap| {
                children(port, soap, "address")
                    .next()
                    .map(|address| (soap, address))
            }) else {
                continue;
            };
            let endpoint = address
                .attribute_value("location")
                .ok_or("SOAP address has no location")?;
            let url = Url::parse(endpoint).map_err(|_| "Invalid SOAP endpoint URL")?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(
                    "SOAP endpoint must be an HTTP(S) URL without credentials or a fragment".into(),
                );
            }

            let (binding, binding_target) =
                definitions.resolve(port, "binding", "binding", service_target)?;
            let policy = children(binding, soap, "binding")
                .next()
                .ok_or("SOAP port is missing a matching SOAP binding")?;
            if policy
                .attribute_value("transport")
                .is_some_and(|transport| transport != "http://schemas.xmlsoap.org/soap/http")
            {
                return Err("Only HTTP SOAP transport is supported".into());
            }
            let (port_type, port_type_target) =
                definitions.resolve(binding, "type", "portType", binding_target)?;
            for operation in children(binding, WSDL, "operation") {
                let Some(soap_operation) = children(operation, soap, "operation").next() else {
                    continue;
                };
                let name = operation
                    .attribute_value("name")
                    .ok_or("Unnamed SOAP operation")?;
                if !visited.insert((soap, endpoint, binding, name)) {
                    continue;
                }
                if requests.len() == MAX_REQUESTS {
                    return Err("WSDL exceeds 100 SOAP requests".into());
                }
                let style = soap_operation
                    .attribute_value("style")
                    .or(policy.attribute_value("style"));
                let rpc = match style.unwrap_or("document") {
                    "document" => false,
                    "rpc" => true,
                    _ => return Err("Unsupported SOAP binding style".into()),
                };
                let input = children(operation, WSDL, "input")
                    .next()
                    .ok_or("SOAP input binding is missing")?;
                let body = children(input, soap, "body")
                    .next()
                    .ok_or("SOAP input body is missing")?;
                let encoding = if soap == SOAP11 {
                    SOAP11_ENCODING
                } else {
                    SOAP12_ENCODING
                };
                let encoded = match body.attribute_value("use") {
                    Some("literal") if body.attribute_value("encodingStyle").is_none() => false,
                    Some("encoded")
                        if rpc
                            && body
                                .attribute_value("encodingStyle")
                                .is_none_or(|value| value == encoding) =>
                    {
                        true
                    }
                    _ => return Err("Unsupported SOAP body encoding".into()),
                };
                let operation_type = children(port_type, WSDL, "operation")
                    .find(|candidate| candidate.attribute_value("name") == Some(name))
                    .ok_or("SOAP operation is missing from its portType")?;
                let input_type = children(operation_type, WSDL, "input")
                    .next()
                    .ok_or("WSDL operation has no input")?;
                let (message, message_target) =
                    definitions.resolve(input_type, "message", "message", port_type_target)?;
                let bound_headers =
                    bound_headers(&definitions, input, soap, binding_target, encoding)?;
                let selection = body.attribute_value("parts");
                let mut parts = message_parts(message, selection)?;
                let in_header = |part: &Element<'_>| {
                    bound_headers.iter().any(|header| {
                        header.message == message
                            && Some(header.part) == part.attribute_value("name")
                    })
                };
                if selection.is_some() && parts.iter().any(in_header) {
                    return Err(
                        "A SOAP message part is explicitly bound to both Header and Body".into(),
                    );
                }
                parts.retain(|part| !in_header(part));
                if rpc {
                    order_rpc_parts(&mut parts, operation_type.attribute_value("parameterOrder"));
                }
                let action = soap_operation
                    .attribute_value("soapAction")
                    .unwrap_or_default();
                let (envelope, headers) = soap_headers(soap, action)?;
                let mut sample = Sample::new(&schemas, soap);
                sample.write(&format!(
                    "<soap:Envelope xmlns:soap=\"{envelope}\" xmlns:xsd=\"{XSD}\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:senc=\"{encoding}\">"
                ))?;
                if !bound_headers.is_empty() {
                    sample.write("<soap:Header>")?;
                    for header in bound_headers {
                        match header.binding {
                            HeaderBinding::Literal(key) => sample.global_element(key, false, 1)?,
                            HeaderBinding::Encoded { namespace, ty } => {
                                sample.encoded_header(header.part, namespace, ty)?;
                            }
                        }
                    }
                    sample.write("</soap:Header>")?;
                }
                sample.write("<soap:Body>")?;
                if rpc {
                    xml_name(name)?;
                    let namespace = body.attribute_value("namespace").unwrap_or(binding_target);
                    sample.write(&format!("<{name} xmlns=\"{}\"", escape_xml(namespace)))?;
                    if encoded {
                        sample.write(&format!(" soap:encodingStyle=\"{encoding}\""))?;
                    }
                    sample.write(">")?;
                    for part in parts {
                        let part_name = part
                            .attribute_value("name")
                            .ok_or("Unnamed RPC message part")?;
                        xml_name(part_name)?;
                        let ty = qname(part, "type", message_target)?;
                        sample.typed_element(part_name, "", ty, encoded, 1)?;
                    }
                    sample.write(&format!("</{name}>"))?;
                } else {
                    for part in parts {
                        let key = qname(part, "element", "")?;
                        sample.global_element(key, false, 1)?;
                    }
                }
                sample.write("</soap:Body></soap:Envelope>")?;
                generated += sample.xml.len();
                if generated > MAX_SAMPLE_TOTAL {
                    return Err("WSDL SOAP samples exceed 1 MiB in total".into());
                }
                let request = Request {
                    name: name.into(),
                    folder: service.attribute_value("name").unwrap_or_default().into(),
                    method: "POST".into(),
                    url: endpoint.into(),
                    headers,
                    body: sample.xml,
                    ..Request::new()
                };
                requests.push(request);
            }
        }
    }
    if requests.is_empty() {
        return Err("No supported SOAP operations with an HTTP endpoint were found".into());
    }
    Ok(requests)
}

fn validate_xml(root: Element<'_>, references: bool) -> Result<(), String> {
    let mut pending = vec![(root, None, 1)];
    let mut visited = 0;
    while let Some((element, parent, depth)) = pending.pop() {
        visited += 1;
        if depth > 64 || visited > 10_000 {
            return Err("WSDL exceeds the XML depth or element limit".into());
        }
        if named(element, WSDL_BUNDLE, "definitions")
            && (!parent.is_some_and(|parent| parent == root)
                || !named(root, WSDL, "definitions")
                || element.attribute_value("targetNamespace").is_none()
                || children(element, WSDL, "types").next().is_some())
        {
            return Err("Invalid scoped WSDL definitions in bundle".into());
        }
        if named(element, XSD, "complexContent") || named(element, XSD, "simpleContent") {
            let mut rules =
                schema_children(element).filter(|child| !named(*child, XSD, "annotation"));
            let rule = rules.next().ok_or("XSD content derivation has no rule")?;
            if !matches!(rule.name().local_part(), "restriction" | "extension")
                || rule.attribute_value("base").is_none()
                || rules.next().is_some()
            {
                return Err(
                    "XSD content derivation requires one extension or restriction with a base"
                        .into(),
                );
            }
        }
        let wsdl_import = named(element, WSDL, "import");
        let include = named(element, XSD, "include");
        let redefine = named(element, XSD, "redefine");
        let overriding = named(element, XSD, "override");
        let xsd_import = named(element, XSD, "import");
        if wsdl_import || include || redefine || overriding || xsd_import {
            let valid_parent = parent.is_some_and(|parent| {
                if wsdl_import {
                    named(parent, WSDL, "definitions")
                } else {
                    named(parent, XSD, "schema")
                }
            });
            if !valid_parent {
                return Err("Unexpected location for WSDL or XSD reference declaration".into());
            }
            if !references
                && (wsdl_import
                    || include
                    || redefine
                    || overriding
                    || element.attribute_value("schemaLocation").is_some())
            {
                return Err("Select the referenced WSDL or XSD files before importing".into());
            }
        }
        if references
            && element
                .attribute_value(("http://www.w3.org/XML/1998/namespace", "base"))
                .is_some_and(|base| !matches!(base, "" | "." | "./"))
        {
            return Err("Selected WSDL and XSD xml:base must be empty, '.' or './'".into());
        }
        pending.extend(
            element
                .children()
                .into_iter()
                .filter_map(|child| child.element())
                .map(|child| (child, Some(element), depth + 1)),
        );
    }
    Ok(())
}

fn redefine_reference<'a>(
    replacement: Element<'a>,
    namespace: &'a str,
    kind: &str,
    name: &'a str,
) -> Result<Option<(Element<'a>, &'static str)>, String> {
    let key = (namespace, name);
    let referenced = |node: Element<'a>, attr| qname(node, attr, namespace);
    if matches!(kind, "simpleType" | "complexType") {
        let rule = if kind == "simpleType" {
            children(replacement, XSD, "restriction").next()
        } else {
            derivation(replacement).map(|(_, rule)| rule)
        }
        .ok_or("XSD redefine type must derive from its original declaration")?;
        if referenced(rule, "base")? != key {
            return Err("XSD redefine type must use its own QName as the base".into());
        }
        return Ok(Some((rule, "base")));
    }
    let mut self_reference = None;
    let mut pending = schema_children(replacement).collect::<Vec<_>>();
    while let Some(node) = pending.pop() {
        if named(node, XSD, kind)
            && node.attribute_value("ref").is_some()
            && referenced(node, "ref")? == key
        {
            if self_reference.is_some()
                || node
                    .attribute_value("minOccurs")
                    .is_some_and(|value| value != "1")
                || node
                    .attribute_value("maxOccurs")
                    .is_some_and(|value| value != "1")
            {
                return Err(
                    "XSD redefine group permits one self-reference with unit occurrence".into(),
                );
            }
            self_reference = Some((node, "ref"));
        }
        pending.extend(schema_children(node));
    }
    Ok(self_reference)
}

fn children<'a>(
    parent: Element<'a>,
    namespace: &'static str,
    local: &'static str,
) -> impl Iterator<Item = Element<'a>> {
    parent
        .children()
        .into_iter()
        .filter_map(|node| node.element())
        .filter(move |element| named(*element, namespace, local))
}

fn named(element: Element<'_>, namespace: &str, local: &str) -> bool {
    let name = element.name();
    name.namespace_uri() == Some(namespace) && name.local_part() == local
}

fn wsdl_namespace(root: Element<'_>) -> &str {
    root.attribute_value("targetNamespace").unwrap_or_default()
}

#[derive(Default)]
struct WsdlDefinitions<'a> {
    components: HashMap<(&'a str, Key<'a>), Element<'a>>,
    services: Vec<(Element<'a>, &'a str)>,
}

impl<'a> WsdlDefinitions<'a> {
    fn new(root: Element<'a>) -> Result<Self, String> {
        let mut definitions = Self::default();
        for node in root
            .children()
            .into_iter()
            .filter_map(|child| child.element())
        {
            if named(node, WSDL_BUNDLE, "definitions") {
                for item in node
                    .children()
                    .into_iter()
                    .filter_map(|child| child.element())
                {
                    definitions.add(item, wsdl_namespace(node))?;
                }
            } else {
                definitions.add(node, wsdl_namespace(root))?;
            }
        }
        Ok(definitions)
    }

    fn add(&mut self, node: Element<'a>, namespace: &'a str) -> Result<(), String> {
        let name = node.name();
        if name.namespace_uri() != Some(WSDL) {
            return Ok(());
        }
        let kind = name.local_part();
        if kind == "service" {
            self.services.push((node, namespace));
        } else if matches!(kind, "binding" | "portType" | "message") {
            let name = node
                .attribute_value("name")
                .ok_or_else(|| format!("Unnamed WSDL {kind}"))?;
            xml_name(name)?;
            if self
                .components
                .insert((kind, (namespace, name)), node)
                .is_some()
            {
                return Err(format!("Duplicate WSDL {kind} in the same namespace"));
            }
        }
        Ok(())
    }

    fn resolve(
        &self,
        owner: Element<'a>,
        attribute: &str,
        kind: &str,
        target: &'a str,
    ) -> Result<(Element<'a>, &'a str), String> {
        let key = qname(owner, attribute, target)?;
        let node = self
            .components
            .get(&(kind, key))
            .copied()
            .ok_or_else(|| format!("Referenced WSDL {kind} is missing in its namespace"))?;
        Ok((node, key.0))
    }
}

fn qname<'a>(
    owner: Element<'a>,
    attribute: &str,
    default_namespace: &'a str,
) -> Result<(&'a str, &'a str), String> {
    let value = owner
        .attribute_value(attribute)
        .ok_or_else(|| format!("Missing WSDL {attribute}"))?
        .trim();
    qname_value(owner, value, default_namespace)
}

fn qname_value<'a>(
    owner: Element<'a>,
    value: &'a str,
    default_namespace: &'a str,
) -> Result<Key<'a>, String> {
    let (namespace, local) = match value.split_once(':') {
        Some((prefix, local)) => {
            xml_name(prefix)?;
            let namespace = owner
                .namespace_uri_for_prefix(prefix)
                .ok_or("Unknown WSDL namespace prefix")?;
            (namespace, local)
        }
        None => (
            owner
                .recursive_default_namespace_uri()
                .filter(|namespace| !namespace.is_empty() && *namespace != WSDL)
                .unwrap_or(default_namespace),
            value,
        ),
    };
    xml_name(local)?;
    Ok((namespace, local))
}

fn xml_name(local: &str) -> Result<(), String> {
    let mut chars = local.chars();
    if !chars.next().is_some_and(xml_name_start) || !chars.all(|character| {
        xml_name_start(character) || matches!(character, '0'..='9' | '-' | '.' | '\u{b7}' | '\u{0300}'..='\u{036f}' | '\u{203f}'..='\u{2040}')
    }) {
        return Err("Unsupported WSDL XML name".into());
    }
    Ok(())
}

fn xml_name_start(character: char) -> bool {
    matches!(character, 'A'..='Z' | 'a'..='z' | '_'
        | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}'
        | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}'
        | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

fn soap_headers(soap: &str, action: &str) -> Result<(&'static str, String), String> {
    if !action
        .bytes()
        .all(|byte| (0x20..=0x7e).contains(&byte) && !matches!(byte, b'"' | b'\\'))
    {
        return Err("SOAP action contains unsupported header characters".into());
    }
    Ok(if soap == SOAP11 {
        (
            "http://schemas.xmlsoap.org/soap/envelope/",
            format!("Content-Type: text/xml; charset=utf-8\nSOAPAction: \"{action}\""),
        )
    } else {
        let mut content_type = "Content-Type: application/soap+xml; charset=utf-8".to_string();
        if !action.is_empty() {
            content_type.push_str(&format!("; action=\"{action}\""));
        }
        ("http://www.w3.org/2003/05/soap-envelope", content_type)
    })
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

type Key<'a> = (&'a str, &'a str);

fn message_parts<'a>(
    message: Element<'a>,
    selection: Option<&str>,
) -> Result<Vec<Element<'a>>, String> {
    let parts = children(message, WSDL, "part").collect::<Vec<_>>();
    if parts.len() > MAX_ITEMS {
        return Err("SOAP input exceeds the message part limit".into());
    }
    let mut declared = HashSet::new();
    for part in &parts {
        let name = part
            .attribute_value("name")
            .ok_or("Unnamed WSDL message part")?;
        xml_name(name)?;
        if !declared.insert(name) {
            return Err("WSDL message part name is repeated".into());
        }
    }
    let Some(selection) = selection else {
        return Ok(parts);
    };
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in selection.split_whitespace() {
        let part = parts
            .iter()
            .find(|part| part.attribute_value("name") == Some(name))
            .ok_or("Selected SOAP message part is missing")?;
        if !seen.insert(name) {
            return Err("Selected SOAP message part is repeated".into());
        }
        selected.push(*part);
    }
    Ok(selected)
}

enum HeaderBinding<'a> {
    Literal(Key<'a>),
    Encoded { namespace: &'a str, ty: Key<'a> },
}

struct BoundHeader<'a> {
    message: Element<'a>,
    part: &'a str,
    binding: HeaderBinding<'a>,
}

fn bound_headers<'a>(
    definitions: &WsdlDefinitions<'a>,
    input: Element<'a>,
    soap: &'static str,
    target: &'a str,
    encoding: &str,
) -> Result<Vec<BoundHeader<'a>>, String> {
    let other_soap = if soap == SOAP11 { SOAP12 } else { SOAP11 };
    if children(input, other_soap, "header").next().is_some() {
        return Err("SOAP input header version does not match the binding".into());
    }
    let mut headers = Vec::new();
    let mut seen = HashSet::new();
    for header in children(input, soap, "header") {
        if headers.len() == MAX_ITEMS {
            return Err("SOAP input exceeds the header binding limit".into());
        }
        if header
            .children()
            .into_iter()
            .filter_map(|node| node.element())
            .any(|child| !named(child, WSDL, "documentation"))
        {
            return Err("SOAP header faults and nested header bindings are unsupported".into());
        }
        let (message, message_target) =
            definitions.resolve(header, "message", "message", target)?;
        let part_name = header
            .attribute_value("part")
            .ok_or("SOAP header binding is missing its part")?;
        xml_name(part_name)?;
        if !seen.insert((message, part_name)) {
            return Err("A SOAP header message part is bound more than once".into());
        }
        let parts = message_parts(message, Some(part_name))?;
        let part = parts[0];
        let namespace = header.attribute_value("namespace");
        let style = header.attribute_value("encodingStyle");
        let binding = match header.attribute_value("use") {
            Some("literal") if style.is_none() && part.attribute_value("type").is_none() => {
                let key = qname(part, "element", "")?;
                if key.0.is_empty() || namespace.is_some_and(|value| value != key.0) {
                    return Err("SOAP literal header requires a qualified element with its declared namespace".into());
                }
                HeaderBinding::Literal(key)
            }
            Some("encoded")
                if style.is_none_or(|value| value == encoding)
                    && part.attribute_value("element").is_none() =>
            {
                let namespace = namespace.unwrap_or(target);
                if namespace.is_empty() {
                    return Err("SOAP encoded header requires a namespace".into());
                }
                HeaderBinding::Encoded {
                    namespace,
                    ty: qname(part, "type", message_target)?,
                }
            }
            _ => return Err("Unsupported SOAP header encoding or message part declaration".into()),
        };
        headers.push(BoundHeader {
            message,
            part: part_name,
            binding,
        });
    }
    Ok(headers)
}

fn order_rpc_parts(parts: &mut [Element<'_>], parameter_order: Option<&str>) {
    if let Some(order) = parameter_order {
        let indices: HashMap<_, _> = order
            .split_whitespace()
            .enumerate()
            .map(|(index, name)| (name, index))
            .collect();
        parts.sort_by_key(|part| {
            part.attribute_value("name")
                .and_then(|name| indices.get(name))
                .copied()
                .unwrap_or(usize::MAX)
        });
    }
}

#[derive(Clone, Copy)]
struct Declaration<'a> {
    node: Element<'a>,
    namespace: &'a str,
    qualified: bool,
    qualified_attributes: bool,
}

impl<'a> Declaration<'a> {
    fn with(self, node: Element<'a>) -> Self {
        Self { node, ..self }
    }

    fn reference(self, attribute: &str) -> Result<Key<'a>, String> {
        qname(self.node, attribute, self.namespace)
    }

    fn ty(self) -> Result<SchemaType<'a>, String> {
        if self.node.attribute_value("type").is_some() {
            return Ok(SchemaType::Named(self.reference("type")?));
        }
        Ok(schema_children(self.node)
            .find(|node| matches!(node.name().local_part(), "simpleType" | "complexType"))
            .map_or(SchemaType::Empty, |node| {
                SchemaType::Inline(self.with(node))
            }))
    }
}

struct Schemas<'a> {
    elements: HashMap<Key<'a>, Declaration<'a>>,
    types: HashMap<Key<'a>, Declaration<'a>>,
    groups: HashMap<Key<'a>, Declaration<'a>>,
    attributes: HashMap<Key<'a>, Declaration<'a>>,
    attribute_groups: HashMap<Key<'a>, Declaration<'a>>,
    has_inline: bool,
}

impl<'a> Schemas<'a> {
    fn new(root: Element<'a>) -> Result<Self, String> {
        let mut registry = Self {
            elements: HashMap::new(),
            types: HashMap::new(),
            groups: HashMap::new(),
            attributes: HashMap::new(),
            attribute_groups: HashMap::new(),
            has_inline: false,
        };
        for parent in children(root, WSDL, "types") {
            for schema in children(parent, XSD, "schema") {
                registry.has_inline = true;
                let namespace = schema
                    .attribute_value("targetNamespace")
                    .unwrap_or_default();
                let qualified = schema.attribute_value("elementFormDefault") == Some("qualified");
                let qualified_attributes =
                    schema.attribute_value("attributeFormDefault") == Some("qualified");
                for node in schema_children(schema) {
                    let table = match node.name().local_part() {
                        "element" => &mut registry.elements,
                        "simpleType" | "complexType" => &mut registry.types,
                        "group" => &mut registry.groups,
                        "attribute" => &mut registry.attributes,
                        "attributeGroup" => &mut registry.attribute_groups,
                        _ => continue,
                    };
                    let name = node
                        .attribute_value("name")
                        .ok_or("Unnamed inline XSD declaration")?;
                    xml_name(name)?;
                    if table
                        .insert(
                            (namespace, name),
                            Declaration {
                                node,
                                namespace,
                                qualified,
                                qualified_attributes,
                            },
                        )
                        .is_some()
                    {
                        return Err("Duplicate inline XSD declaration".into());
                    }
                }
            }
        }
        Ok(registry)
    }
}

#[derive(Clone, Copy)]
enum SchemaType<'a> {
    Named(Key<'a>),
    Inline(Declaration<'a>),
    Empty,
}

struct Sample<'a, 's> {
    schemas: &'s Schemas<'a>,
    xml: String,
    soap: &'static str,
    nodes: usize,
    active: HashSet<(&'static str, Key<'a>)>,
    encoded_header: bool,
}

impl<'a, 's> Sample<'a, 's> {
    fn new(schemas: &'s Schemas<'a>, soap: &'static str) -> Self {
        Self {
            schemas,
            xml: String::new(),
            soap,
            nodes: 0,
            active: HashSet::new(),
            encoded_header: false,
        }
    }

    fn write(&mut self, text: &str) -> Result<(), String> {
        if self.xml.len() + text.len() > MAX_SAMPLE {
            return Err("SOAP sample exceeds 256 KiB".into());
        }
        self.xml.push_str(text);
        Ok(())
    }

    fn enter(&mut self, depth: usize) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > 4096 || depth > MAX_SAMPLE_DEPTH {
            return Err("SOAP sample exceeds the element or depth limit".into());
        }
        Ok(())
    }

    fn expanding(
        &mut self,
        kind: &'static str,
        key: Key<'a>,
        render: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.active.insert((kind, key)) {
            return Err("Cyclic inline XSD reference".into());
        }
        let result = render(self);
        self.active.remove(&(kind, key));
        result
    }

    fn global_element(&mut self, key: Key<'a>, encoded: bool, depth: usize) -> Result<(), String> {
        match self.schemas.elements.get(&key).copied() {
            Some(declaration) => self.expanding("element", key, |sample| {
                sample.element(
                    key.1,
                    key.0,
                    declaration.ty()?,
                    value(declaration.node),
                    encoded,
                    depth,
                )
            }),
            None if !self.schemas.has_inline => {
                self.element(key.1, key.0, SchemaType::Empty, None, encoded, depth)
            }
            None => Err("Referenced inline XSD element is missing".into()),
        }
    }

    fn typed_element(
        &mut self,
        name: &str,
        namespace: &str,
        ty: Key<'a>,
        encoded: bool,
        depth: usize,
    ) -> Result<(), String> {
        self.element(name, namespace, SchemaType::Named(ty), None, encoded, depth)
    }

    fn encoded_header(&mut self, name: &str, namespace: &str, ty: Key<'a>) -> Result<(), String> {
        self.encoded_header = true;
        let result = self.typed_element(name, namespace, ty, true, 1);
        self.encoded_header = false;
        result
    }

    fn start_element(&mut self, name: &str, namespace: &str, depth: usize) -> Result<(), String> {
        self.write(&format!("<{name} xmlns=\"{}\"", escape_xml(namespace)))?;
        if self.encoded_header && depth == 1 {
            let encoding = if self.soap == SOAP11 {
                SOAP11_ENCODING
            } else {
                SOAP12_ENCODING
            };
            self.write(&format!(" soap:encodingStyle=\"{encoding}\""))?;
        }
        Ok(())
    }

    fn element(
        &mut self,
        name: &str,
        namespace: &str,
        ty: SchemaType<'a>,
        example: Option<&str>,
        encoded: bool,
        depth: usize,
    ) -> Result<(), String> {
        self.enter(depth)?;
        if let Some(array) = self.array_type(ty)? {
            if !encoded {
                return Err("SOAP encoded arrays require an RPC/encoded binding".into());
            }
            return match ty {
                SchemaType::Named(key) => self.expanding("array", key, |sample| {
                    sample.array(name, namespace, &array, &array.dimensions, depth)
                }),
                _ => self.array(name, namespace, &array, &array.dimensions, depth),
            };
        }
        self.start_element(name, namespace, depth)?;
        if encoded {
            if let SchemaType::Named(key) = ty {
                if key.0 == XSD {
                    self.write(&format!(" xsi:type=\"xsd:{}\"", key.1))?;
                } else if key.0.is_empty() {
                    self.write(&format!(" xsi:type=\"{}\"", key.1))?;
                } else {
                    self.write(&format!(
                        " xmlns:typ=\"{}\" xsi:type=\"typ:{}\"",
                        escape_xml(key.0),
                        key.1
                    ))?;
                }
            }
        }
        for attribute in self.attributes(ty, depth + 1)? {
            self.render_attribute(attribute, depth + 1)?;
        }
        let content = self.xml.len();
        self.write(">")?;
        if let Some(example) = example {
            self.write(&escape_xml(example))?;
        } else {
            self.content(ty, encoded, depth + 1)?;
        }
        if self.xml.len() == content + 1 {
            self.xml.truncate(content);
            self.write("/>")
        } else {
            self.write(&format!("</{name}>"))
        }
    }

    fn declaration(&self, ty: SchemaType<'a>) -> Result<Option<Declaration<'a>>, String> {
        match ty {
            SchemaType::Named(key) if key.0 != XSD => self
                .schemas
                .types
                .get(&key)
                .copied()
                .map(Some)
                .ok_or_else(|| "Referenced inline XSD type is missing".into()),
            SchemaType::Inline(declaration) => Ok(Some(declaration)),
            _ => Ok(None),
        }
    }

    fn content(&mut self, ty: SchemaType<'a>, encoded: bool, depth: usize) -> Result<(), String> {
        self.enter(depth)?;
        if let Some(declaration) = self.declaration(ty)? {
            if declaration.node.name().local_part() == "complexType" {
                return match ty {
                    SchemaType::Named(key) => self.expanding("type", key, |sample| {
                        sample.complex(declaration, encoded, depth)
                    }),
                    _ => self.complex(declaration, encoded, depth),
                };
            }
        }
        let scalar = self.scalar(ty, &mut HashSet::new(), depth)?;
        self.write(&escape_xml(&scalar))
    }

    fn scalar(
        &self,
        ty: SchemaType<'a>,
        stack: &mut HashSet<Key<'a>>,
        depth: usize,
    ) -> Result<String, String> {
        if depth > MAX_SAMPLE_DEPTH {
            return Err("XSD simple type exceeds the depth limit".into());
        }
        match ty {
            SchemaType::Empty => Ok(String::new()),
            SchemaType::Named((XSD, name)) => builtin_example(name).map(str::to_owned),
            SchemaType::Named(key) => {
                if !stack.insert(key) {
                    return Err("Cyclic inline XSD simple type".into());
                }
                let declaration = self
                    .declaration(ty)?
                    .ok_or("Missing inline XSD simple type")?;
                let result = self.scalar(SchemaType::Inline(declaration), stack, depth + 1);
                stack.remove(&key);
                result
            }
            SchemaType::Inline(declaration) => {
                if let Some(("simpleContent", rule)) = derivation(declaration.node) {
                    let context = declaration.with(rule);
                    let base = if children(rule, XSD, "simpleType").next().is_some() {
                        inline_simple(context)?
                    } else {
                        SchemaType::Named(context.reference("base")?)
                    };
                    let example = self.scalar(base, stack, depth + 1)?;
                    return Ok(scalar_example(rule, example));
                }
                let rule = schema_children(declaration.node)
                    .find(|element| {
                        matches!(
                            element.name().local_part(),
                            "restriction" | "list" | "union"
                        )
                    })
                    .ok_or("Unsupported inline XSD simple type")?;
                let kind = rule.name().local_part();
                let context = declaration.with(rule);
                let member = match kind {
                    "restriction" => {
                        if rule.attribute_value("base").is_some() {
                            SchemaType::Named(context.reference("base")?)
                        } else {
                            inline_simple(context)?
                        }
                    }
                    "list" if rule.attribute_value("itemType").is_some() => {
                        SchemaType::Named(context.reference("itemType")?)
                    }
                    "union" if rule.attribute_value("memberTypes").is_some() => {
                        let name = rule
                            .attribute_value("memberTypes")
                            .and_then(|members| members.split_whitespace().next())
                            .ok_or("XSD union has no member types")?;
                        SchemaType::Named(qname_value(rule, name, declaration.namespace)?)
                    }
                    _ => inline_simple(context)?,
                };
                let base = self.scalar(member, stack, depth + 1)?;
                if kind != "restriction" {
                    return Ok(base);
                }
                Ok(scalar_example(rule, base))
            }
        }
    }

    fn attributes(
        &mut self,
        ty: SchemaType<'a>,
        depth: usize,
    ) -> Result<Vec<AttributeUse<'a>>, String> {
        if depth > MAX_SAMPLE_DEPTH {
            return Err("Cyclic or too-deep inline XSD attribute inheritance".into());
        }
        let Some(context) = self.declaration(ty)? else {
            return Ok(Vec::new());
        };
        if context.node.name().local_part() != "complexType" {
            return Ok(Vec::new());
        }
        let derived = derivation(context.node);
        let mut inherited = Vec::new();
        if let Some((_, rule)) = derived {
            if rule.attribute_value("base").is_some() {
                inherited = self.attributes(
                    SchemaType::Named(context.with(rule).reference("base")?),
                    depth + 1,
                )?;
            }
        }
        let mut direct = Vec::new();
        self.attribute_members(
            context.with(derived.map_or(context.node, |(_, rule)| rule)),
            &mut direct,
            depth,
        )?;
        let restricts = derived.is_some_and(|(_, rule)| named(rule, XSD, "restriction"));
        for attribute in direct {
            if let Some(index) = inherited
                .iter()
                .position(|prior| prior.key == attribute.key)
            {
                if !restricts {
                    return Err("Duplicate inherited XSD attribute".into());
                }
                if inherited[index].mode == "required" && attribute.mode != "required" {
                    return Err(
                        "XSD restriction cannot relax a required inherited attribute".into(),
                    );
                }
                inherited[index] = attribute;
            } else {
                inherited.push(attribute);
            }
            if inherited.len() > 4096 {
                return Err("XSD type exceeds the inherited attribute limit".into());
            }
        }
        Ok(inherited)
    }

    fn attribute_members(
        &mut self,
        context: Declaration<'a>,
        attributes: &mut Vec<AttributeUse<'a>>,
        depth: usize,
    ) -> Result<(), String> {
        for node in schema_children(context.node) {
            match node.name().local_part() {
                "attribute" => {
                    self.enter(depth)?;
                    let attribute = self.attribute_use(context.with(node))?;
                    if attributes.iter().any(|other| other.key == attribute.key) {
                        return Err("Duplicate XSD attribute declaration".into());
                    }
                    attributes.push(attribute);
                }
                "attributeGroup" => {
                    self.enter(depth)?;
                    let key = context.with(node).reference("ref")?;
                    let group = self
                        .schemas
                        .attribute_groups
                        .get(&key)
                        .copied()
                        .ok_or("Missing inline XSD attribute group")?;
                    self.expanding("attribute group", key, |sample| {
                        sample.attribute_members(group, attributes, depth + 1)
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn attribute_use(&mut self, context: Declaration<'a>) -> Result<AttributeUse<'a>, String> {
        let node = context.node;
        let mode = node.attribute_value("use").unwrap_or("optional");
        if !matches!(mode, "prohibited" | "optional" | "required") {
            return Err("Invalid XSD attribute use".into());
        }
        let (key, declaration) = if node.attribute_value("ref").is_some() {
            let key = context.reference("ref")?;
            let declaration = self
                .schemas
                .attributes
                .get(&key)
                .copied()
                .ok_or("Missing referenced inline XSD attribute")?;
            (key, declaration)
        } else {
            let name = node
                .attribute_value("name")
                .ok_or("Unnamed inline XSD attribute")?;
            xml_name(name)?;
            let qualified = node
                .attribute_value("form")
                .map_or(context.qualified_attributes, |form| form == "qualified");
            (
                (if qualified { context.namespace } else { "" }, name),
                context,
            )
        };
        Ok(AttributeUse {
            key,
            declaration,
            example: value(node).or_else(|| value(declaration.node)),
            mode,
        })
    }

    fn render_attribute(
        &mut self,
        attribute: AttributeUse<'a>,
        depth: usize,
    ) -> Result<(), String> {
        let AttributeUse {
            key,
            declaration,
            example,
            mode,
        } = attribute;
        if mode == "prohibited" || mode == "optional" && example.is_none() {
            return Ok(());
        }
        let text = match example {
            Some(value) => value.to_owned(),
            None => self.scalar(declaration.ty()?, &mut HashSet::new(), depth + 1)?,
        };
        self.enter(depth)?;
        let (namespace, name) = key;
        if namespace.is_empty() {
            self.write(&format!(" {name}=\"{}\"", escape_xml(&text)))
        } else {
            self.write(&format!(
                " xmlns:a{0}=\"{1}\" a{0}:{name}=\"{2}\"",
                self.nodes,
                escape_xml(namespace),
                escape_xml(&text)
            ))
        }
    }
    fn complex(
        &mut self,
        declaration: Declaration<'a>,
        encoded: bool,
        depth: usize,
    ) -> Result<(), String> {
        let node = match derivation(declaration.node) {
            Some(("simpleContent", _)) => {
                let ty = SchemaType::Inline(declaration);
                let text = self.scalar(ty, &mut HashSet::new(), depth + 1)?;
                return self.write(&escape_xml(&text));
            }
            Some((_, rule)) => {
                if rule.name().local_part() == "extension" {
                    self.content(
                        SchemaType::Named(declaration.with(rule).reference("base")?),
                        encoded,
                        depth + 1,
                    )?;
                }
                rule
            }
            None => declaration.node,
        };
        for child in schema_children(node).filter(|node| is_particle(node.name().local_part())) {
            self.particle(declaration.with(child), encoded, depth + 1)?;
        }
        Ok(())
    }

    fn particle(
        &mut self,
        declaration: Declaration<'a>,
        encoded: bool,
        depth: usize,
    ) -> Result<(), String> {
        self.enter(depth)?;
        let node = declaration.node;
        let repetitions = occurrences(node)?;
        let choice = if named(node, XSD, "choice") {
            choice_particle(node, repetitions > 0)?
        } else {
            None
        };
        for _ in 0..repetitions {
            match node.name().local_part() {
                "element" if node.attribute_value("ref").is_some() => {
                    self.global_element(declaration.reference("ref")?, encoded, depth + 1)?;
                }
                "element" => {
                    let name = node
                        .attribute_value("name")
                        .ok_or("Unnamed inline XSD element")?;
                    xml_name(name)?;
                    let qualified = node
                        .attribute_value("form")
                        .map_or(declaration.qualified, |form| form == "qualified");
                    let namespace = if qualified { declaration.namespace } else { "" };
                    self.element(
                        name,
                        namespace,
                        declaration.ty()?,
                        value(node),
                        encoded,
                        depth + 1,
                    )?;
                }
                "sequence" | "all" => {
                    for child in
                        schema_children(node).filter(|child| is_particle(child.name().local_part()))
                    {
                        self.particle(declaration.with(child), encoded, depth + 1)?;
                    }
                }
                "choice" => {
                    if let Some(child) = choice {
                        self.particle(declaration.with(child), encoded, depth + 1)?;
                    }
                }
                "group" => {
                    let key = declaration.reference("ref")?;
                    let group = self
                        .schemas
                        .groups
                        .get(&key)
                        .copied()
                        .ok_or("Missing inline XSD model group")?;
                    self.expanding("group", key, |sample| {
                        for child in schema_children(group.node)
                            .filter(|child| is_particle(child.name().local_part()))
                        {
                            sample.particle(group.with(child), encoded, depth + 1)?;
                        }
                        Ok(())
                    })?;
                }
                "any" => {
                    let namespace = wildcard_namespace(declaration)?;
                    let name = (0..=self.schemas.elements.len())
                        .map(|index| format!("_insomnium_any_{index}"))
                        .find(|name| {
                            !self
                                .schemas
                                .elements
                                .contains_key(&(namespace, name.as_str()))
                        })
                        .ok_or("No undeclared XSD wildcard sample name is available")?;
                    self.element(&name, namespace, SchemaType::Empty, None, false, depth + 1)?;
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    fn array_type(&self, ty: SchemaType<'a>) -> Result<Option<Array<'a>>, String> {
        let Some(declaration) = self.declaration(ty)? else {
            return Ok(None);
        };
        let Some(("complexContent", rule)) = derivation(declaration.node) else {
            return Ok(None);
        };
        let base = declaration.with(rule).reference("base")?;
        if !matches!(base, (SOAP11_ENCODING | SOAP12_ENCODING, "Array")) {
            return Ok(None);
        }

        let mut array_type = None;
        let mut item_type = None;
        let mut sizes = None;
        for attribute in children(rule, XSD, "attribute") {
            if let Some(value) = attribute.attribute_value((WSDL, "arrayType")) {
                array_type = Some((attribute, value));
            }
            let name = attribute.attribute_value("ref").unwrap_or_default();
            if name.split(':').next_back() == Some("itemType") {
                item_type = value(attribute).map(|value| (attribute, value));
            } else if name.split(':').next_back() == Some("arraySize") {
                sizes = value(attribute);
            }
        }
        let (item, dimensions) = if let Some((attribute, value)) = array_type {
            let index = value
                .find('[')
                .ok_or("SOAP Array type is missing dimensions")?;
            let item = qname_value(attribute, &value[..index], declaration.namespace)?;
            (item, array_dimensions(&value[index..])?)
        } else if let Some((attribute, value)) = item_type {
            let item = qname_value(attribute, value, declaration.namespace)?;
            let dimensions = sizes
                .unwrap_or("*")
                .split_whitespace()
                .map(dimension)
                .collect::<Result<Vec<_>, _>>()?;
            (item, vec![dimensions])
        } else {
            return Err("SOAP Array restriction has no item type".into());
        };
        if item.0 == XSD {
            builtin_example(item.1)?;
        } else if !self.schemas.types.contains_key(&item) {
            return Err("SOAP Array refers to a missing item type".into());
        }
        if dimensions.is_empty()
            || dimensions.len() > 4
            || dimensions.iter().any(|rank| {
                rank.is_empty() || rank.len() > 4 || rank.iter().product::<usize>() > MAX_ITEMS
            })
            || dimensions
                .iter()
                .flatten()
                .try_fold(1usize, |count, size| count.checked_mul(*size))
                .is_none_or(|count| count > MAX_ITEMS)
        {
            return Err("SOAP Array exceeds the rank or item limit".into());
        }
        let (outer, inner) = dimensions
            .split_last()
            .ok_or("SOAP Array is missing dimensions")?;
        let accessor = self.array_accessor(
            declaration.with(rule),
            if inner.is_empty() { item } else { base },
            outer,
        )?;
        Ok(Some(Array {
            item,
            dimensions,
            accessor,
        }))
    }

    fn array_accessor(
        &self,
        declaration: Declaration<'a>,
        item: Key<'a>,
        outer: &[usize],
    ) -> Result<Option<Accessor<'a>>, String> {
        let mut particles =
            schema_children(declaration.node).filter(|node| is_particle(node.name().local_part()));
        let Some(mut node) = particles.next() else {
            return Ok(None);
        };
        if particles.next().is_some() {
            return Err("Unsupported declared SOAP array particle layout".into());
        }
        if matches!(node.name().local_part(), "sequence" | "all" | "choice") {
            if occurrences(node)? != 1
                || node
                    .attribute_value("maxOccurs")
                    .is_some_and(|value| value != "1")
            {
                return Err("SOAP array compositor repetition is unsupported".into());
            }
            let mut children =
                schema_children(node).filter(|node| is_particle(node.name().local_part()));
            node = children
                .next()
                .ok_or("SOAP array does not declare an accessor")?;
            if children.next().is_some() {
                return Err("Multiple declared SOAP array accessors are unsupported".into());
            }
        }
        if node.name().local_part() != "element" {
            return Err("SOAP array accessor must be an element".into());
        }
        let count = outer.iter().product::<usize>();
        let minimum = occurrences(node)?;
        let maximum = match node.attribute_value("maxOccurs") {
            Some("unbounded") => usize::MAX,
            value => value
                .unwrap_or("1")
                .parse::<usize>()
                .map_err(|_| "Invalid SOAP array accessor maxOccurs")?,
        };
        if !(minimum..=maximum).contains(&count) {
            return Err("SOAP array extent conflicts with accessor minOccurs/maxOccurs".into());
        }
        let local = declaration.with(node);
        let (name, namespace, content) = if node.attribute_value("ref").is_some() {
            let key = local.reference("ref")?;
            let target = self
                .schemas
                .elements
                .get(&key)
                .copied()
                .ok_or("Missing SOAP array accessor element")?;
            (key.1, key.0, target)
        } else {
            let name = node
                .attribute_value("name")
                .ok_or("Unnamed SOAP array accessor")?;
            let qualified = node
                .attribute_value("form")
                .map_or(local.qualified, |form| form == "qualified");
            (name, if qualified { local.namespace } else { "" }, local)
        };
        xml_name(name)?;
        if matches!(item, (SOAP11_ENCODING | SOAP12_ENCODING, "Array"))
            && value(content.node).is_some()
        {
            return Err("Nested SOAP arrays cannot use a scalar accessor value".into());
        }
        match content.ty()? {
            SchemaType::Empty => {}
            SchemaType::Named(actual) if actual == item => {}
            _ => return Err("SOAP array accessor type does not match its item type".into()),
        }
        Ok(Some(Accessor {
            name,
            namespace,
            example: value(content.node),
        }))
    }

    fn array(
        &mut self,
        name: &str,
        namespace: &str,
        array: &Array<'a>,
        dimensions: &[Vec<usize>],
        depth: usize,
    ) -> Result<(), String> {
        self.enter(depth)?;
        let (outer, inner) = dimensions
            .split_last()
            .ok_or("SOAP Array is missing dimensions")?;
        self.start_element(name, namespace, depth)?;
        self.write(" xsi:type=\"senc:Array\"")?;
        let (item_ns, item) = array.item;
        let item_name = if item_ns == XSD {
            format!("xsd:{item}")
        } else if item_ns.is_empty() {
            item.to_owned()
        } else {
            self.write(&format!(" xmlns:arr=\"{}\"", escape_xml(item_ns)))?;
            format!("arr:{item}")
        };
        if self.soap == SOAP11 {
            let mut descriptor = item_name;
            for rank in inner {
                descriptor.push('[');
                descriptor.push_str(&",".repeat(rank.len() - 1));
                descriptor.push(']');
            }
            descriptor.push('[');
            descriptor.push_str(
                &outer
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            );
            descriptor.push(']');
            self.write(&format!(" senc:arrayType=\"{descriptor}\""))?;
        } else {
            let item_name = if inner.is_empty() {
                item_name.as_str()
            } else {
                "senc:Array"
            };
            let sizes = outer
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            self.write(&format!(
                " senc:itemType=\"{item_name}\" senc:arraySize=\"{sizes}\""
            ))?;
        }
        self.write(">")?;
        // A declared accessor names only the direct children of the restricted array.
        let accessor = array
            .accessor
            .filter(|_| dimensions.len() == array.dimensions.len())
            .unwrap_or(Accessor {
                name: "item",
                namespace: "",
                example: None,
            });
        for _ in 0..outer.iter().product::<usize>() {
            if inner.is_empty() {
                self.element(
                    accessor.name,
                    accessor.namespace,
                    SchemaType::Named(array.item),
                    accessor.example,
                    true,
                    depth + 1,
                )?;
            } else {
                self.array(accessor.name, accessor.namespace, array, inner, depth + 1)?;
            }
        }
        self.write(&format!("</{name}>"))
    }
}

struct AttributeUse<'a> {
    key: Key<'a>,
    declaration: Declaration<'a>,
    example: Option<&'a str>,
    mode: &'a str,
}

fn choice_particle(node: Element<'_>, required: bool) -> Result<Option<Element<'_>>, String> {
    let mut selected = None;
    let mut wildcard = None;
    let mut optional = false;
    for child in schema_children(node) {
        match child.name().local_part() {
            "annotation" => continue,
            "element" | "sequence" | "choice" | "group" | "any" => {}
            _ => return Err("Invalid particle in XSD choice".into()),
        }
        if occurrences(child)? == 0 {
            optional = true;
        } else if selected.is_none() && !named(child, XSD, "any") {
            selected = Some(child);
        } else if wildcard.is_none()
            && named(child, XSD, "any")
            && matches!(
                child.attribute_value("processContents"),
                Some("skip" | "lax")
            )
        {
            wildcard = Some(child);
        }
    }
    let selected = selected.or(wildcard);
    if selected.is_some() || optional || !required {
        Ok(selected)
    } else {
        Err("Required XSD choice has no supported branch".into())
    }
}

fn wildcard_namespace(declaration: Declaration<'_>) -> Result<&str, String> {
    let node = declaration.node;
    match node.attribute_value("processContents").unwrap_or("strict") {
        "skip" | "lax" => {}
        "strict" => {
            return Err("Required strict XSD wildcard samples need a declared element".into());
        }
        _ => return Err("Invalid XSD wildcard processContents".into()),
    }
    if node.attribute_value("notNamespace").is_some() || node.attribute_value("notQName").is_some()
    {
        return Err("XSD wildcard exclusion constraints require an explicit sample".into());
    }
    let constraint = node.attribute_value("namespace").unwrap_or("##any");
    let namespace = match constraint.trim() {
        "##any" => "",
        "##other" => {
            if declaration.namespace == "urn:insomnium:wildcard" {
                "urn:insomnium:wildcard:other"
            } else {
                "urn:insomnium:wildcard"
            }
        }
        list => {
            let mut selected = None;
            for token in list.split_whitespace() {
                let namespace = match token {
                    "##local" => "",
                    "##targetNamespace" => declaration.namespace,
                    token if token.starts_with("##") => {
                        return Err("Invalid XSD wildcard namespace constraint".into());
                    }
                    token => {
                        Url::parse(token).map_err(
                            |_| "XSD wildcard sample requires an absolute namespace URI",
                        )?;
                        token
                    }
                };
                selected.get_or_insert(namespace);
            }
            selected.ok_or("XSD wildcard namespace constraint is empty")?
        }
    };
    if matches!(
        namespace,
        "http://www.w3.org/XML/1998/namespace" | "http://www.w3.org/2000/xmlns/"
    ) {
        return Err("XSD wildcard sample cannot use a reserved XML namespace".into());
    }
    if !namespace.is_empty()
        && (namespace.chars().any(char::is_whitespace) || Url::parse(namespace).is_err())
    {
        return Err("XSD wildcard sample requires an absolute namespace URI".into());
    }
    Ok(namespace)
}

struct Array<'a> {
    item: Key<'a>,
    dimensions: Vec<Vec<usize>>,
    accessor: Option<Accessor<'a>>,
}

#[derive(Clone, Copy)]
struct Accessor<'a> {
    name: &'a str,
    namespace: &'a str,
    example: Option<&'a str>,
}

fn array_dimensions(mut source: &str) -> Result<Vec<Vec<usize>>, String> {
    let mut ranks = Vec::new();
    while !source.is_empty() {
        let (rank, rest) = source
            .strip_prefix('[')
            .and_then(|value| value.split_once(']'))
            .ok_or("Malformed SOAP Array dimensions")?;
        if ranks.len() == 4 {
            return Err("SOAP Array exceeds the rank limit".into());
        }
        let dimensions = rank
            .split(',')
            .map(dimension)
            .collect::<Result<Vec<_>, _>>()?;
        ranks.push(dimensions);
        source = rest;
    }
    Ok(ranks)
}

fn dimension(size: &str) -> Result<usize, String> {
    match size.trim() {
        "" | "*" => Ok(1),
        size => size
            .parse::<usize>()
            .ok()
            .filter(|size| *size <= MAX_ITEMS)
            .ok_or_else(|| "SOAP Array dimension exceeds the item limit or is invalid".into()),
    }
}

fn occurrences(node: Element<'_>) -> Result<usize, String> {
    let min = node
        .attribute_value("minOccurs")
        .unwrap_or("1")
        .parse::<usize>()
        .ok()
        .filter(|min| *min <= MAX_ITEMS)
        .ok_or("Invalid or excessive XSD minOccurs")?;
    if let Some(max) = node
        .attribute_value("maxOccurs")
        .filter(|value| *value != "unbounded")
    {
        if max.parse::<usize>().ok().is_none_or(|max| max < min) {
            return Err("Invalid XSD maxOccurs".into());
        }
    }
    Ok(min)
}

fn derivation(node: Element<'_>) -> Option<(&str, Element<'_>)> {
    let content = schema_children(node).find(|child| {
        matches!(
            child.name().local_part(),
            "simpleContent" | "complexContent"
        )
    })?;
    let rule = schema_children(content)
        .find(|child| matches!(child.name().local_part(), "restriction" | "extension"))?;
    Some((content.name().local_part(), rule))
}

fn inline_simple(declaration: Declaration<'_>) -> Result<SchemaType<'_>, String> {
    children(declaration.node, XSD, "simpleType")
        .next()
        .map(|node| SchemaType::Inline(declaration.with(node)))
        .ok_or_else(|| "Inline XSD type is missing a member or base".into())
}

fn schema_children(node: Element<'_>) -> impl Iterator<Item = Element<'_>> {
    node.children()
        .into_iter()
        .filter_map(|child| child.element())
        .filter(|child| child.name().namespace_uri() == Some(XSD))
}

fn is_particle(local: &str) -> bool {
    matches!(
        local,
        "element" | "sequence" | "choice" | "all" | "group" | "any"
    )
}

fn value(node: Element<'_>) -> Option<&str> {
    node.attribute_value("fixed")
        .or_else(|| node.attribute_value("default"))
}

fn scalar_example(rule: Element<'_>, base: String) -> String {
    children(rule, XSD, "enumeration")
        .next()
        .or_else(|| children(rule, XSD, "minInclusive").next())
        .and_then(|facet| facet.attribute_value("value"))
        .map(str::to_owned)
        .unwrap_or(base)
}

fn builtin_example(name: &str) -> Result<&'static str, String> {
    Ok(match name {
        "anyType" | "anySimpleType" | "anyAtomicType" => "",
        "string" | "normalizedString" | "token" => "example",
        "Name" | "NCName" | "NMTOKEN" | "NMTOKENS" | "ID" | "IDREF" | "IDREFS" | "ENTITY"
        | "ENTITIES" | "QName" | "NOTATION" => "example",
        "boolean" => "false",
        "decimal" | "double" | "float" | "integer" | "long" | "int" | "short" | "byte"
        | "nonNegativeInteger" | "nonPositiveInteger" | "unsignedLong" | "unsignedInt"
        | "unsignedShort" | "unsignedByte" => "0",
        "positiveInteger" => "1",
        "negativeInteger" => "-1",
        "date" => "2000-01-01",
        "time" => "00:00:00Z",
        "dateTime" | "dateTimeStamp" => "2000-01-01T00:00:00Z",
        "duration" | "dayTimeDuration" => "PT0S",
        "yearMonthDuration" => "P0M",
        "gYear" => "2000",
        "gYearMonth" => "2000-01",
        "gMonth" => "--01",
        "gMonthDay" => "--01-01",
        "gDay" => "---01",
        "hexBinary" => "00",
        "base64Binary" => "AA==",
        "language" => "en",
        "anyURI" => "https://example.invalid/",
        _ => return Err("Unsupported builtin XSD type".into()),
    })
}
