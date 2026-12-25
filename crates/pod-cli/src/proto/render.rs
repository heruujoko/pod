//! Renders validated contracts as Rust source files.

use super::{
    contract::{Contract, Side},
    service::{ServiceGenerator, ServiceSpec},
    Files, HEADER,
};
use anyhow::{Context, Result};
use proc_macro2::{Literal, TokenStream};
use prost_build::Module;
use prost_reflect::FileDescriptor;
use quote::{format_ident, quote};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

pub fn render(contracts: Vec<Contract>) -> Result<Files> {
    let mut specs = BTreeMap::new();
    let mut requests = Vec::new();
    let mut config = prost_build::Config::new();
    config
        .type_attribute(
            ".",
            "#[derive(serde::Serialize, serde::Deserialize)]\n#[serde(rename_all = \"camelCase\")]",
        )
        // Serde accepts `default` on structs only, so enums and oneofs must not get it.
        .message_attribute(".", "#[serde(default)]");
    for contract in &contracts {
        for (field, rename) in &contract.renames {
            config.field_attribute(field, rename);
        }
        for service in &contract.descriptor.service {
            specs.insert(
                format!("{}.{}", contract.descriptor.package(), service.name()),
                ServiceSpec {
                    side: contract.side,
                    bindings: contract.bindings.clone(),
                },
            );
        }
        requests.push((contract.package.clone(), contract.descriptor.clone()));
    }
    config.service_generator(Box::new(ServiceGenerator::new(specs)));
    let mut sources = config.generate(requests).context("generating messages")?;

    let mut files = Files::new();
    for contract in &contracts {
        let source = sources.remove(&contract.package).unwrap_or_default();
        files.insert(
            output_path(contract),
            format(&source).with_context(|| {
                format!("formatting code for proto/{}", contract.descriptor.name())
            })?,
        );
    }
    files.insert("descriptors.rs".into(), descriptor_set(&contracts)?);
    files.insert(
        "mod.rs".into(),
        format(&root_module(&contracts).to_string())?,
    );
    Ok(files)
}

fn output_path(contract: &Contract) -> PathBuf {
    let stem = contract.module.trim_start_matches("r#");
    [contract.side.dir(), &format!("{stem}.rs")]
        .iter()
        .collect()
}

fn format(source: &str) -> Result<String> {
    let file = syn::parse_file(source)?;
    Ok(format!("{HEADER}\n{}", prettyplease::unparse(&file)))
}

/// The contracts and everything they import, encoded for gRPC server reflection.
fn descriptor_set(contracts: &[Contract]) -> Result<String> {
    /// Add `file` after its imports, because readers may resolve names in order.
    fn add(file: &FileDescriptor, added: &mut HashSet<String>, set: &mut Vec<u8>) {
        if added.insert(file.name().to_owned()) {
            for import in file.dependencies() {
                add(&import, added, set);
            }
            // `FileDescriptorSet` has the single field `repeated FileDescriptorProto file = 1`.
            // Its Prost type cannot be used, because it would drop the HTTP annotations.
            prost::encoding::bytes::encode(1, &file.encode_to_vec(), set);
        }
    }
    let mut added = HashSet::new();
    let mut set = Vec::new();
    for contract in contracts {
        add(&contract.file, &mut added, &mut set);
    }
    let set = Literal::byte_string(&set);
    format(
        &quote! {
            #[doc = " Encoded `FileDescriptorSet` of all contracts and their imports."]
            pub const FILE_DESCRIPTOR_SET: &[u8] = #set;
        }
        .to_string(),
    )
}

/// `api::<file>` and `external::<file>` are the public paths. The code itself is nested by package
/// because Prost refers to types of other packages relative to that nesting.
fn root_module(contracts: &[Contract]) -> TokenStream {
    let aliases = [Side::Incoming, Side::Outgoing].map(|side| {
        let dir = format_ident!("{}", side.dir());
        let uses = contracts.iter().filter(|c| c.side == side).map(|contract| {
            let path = contract.package.parts().map(|part| format_ident!("{part}"));
            let module = format_ident!("{}", contract.module);
            quote!(pub use super::packages #(::#path)* as #module;)
        });
        quote!(pub mod #dir { #(#uses)* })
    });
    let mut packages = PackageTree::default();
    for contract in contracts {
        packages.insert(&contract.package, output_path(contract));
    }
    let packages = packages.render();
    quote! {
        mod descriptors;
        pub use descriptors::FILE_DESCRIPTOR_SET;
        #(#aliases)*
        pub mod packages { #packages }
    }
}

#[derive(Default)]
struct PackageTree {
    source: Option<PathBuf>,
    children: BTreeMap<String, PackageTree>,
}

impl PackageTree {
    fn insert(&mut self, package: &Module, source: PathBuf) {
        let mut node = self;
        for part in package.parts() {
            node = node.children.entry(part.to_owned()).or_default();
        }
        node.source = Some(source);
    }

    fn render(&self) -> TokenStream {
        let include = self.source.as_ref().map(|path| {
            let path = path.to_string_lossy().replace('\\', "/");
            quote!(include!(#path);)
        });
        let children = self.children.iter().map(|(name, child)| {
            let name = format_ident!("{name}");
            let child = child.render();
            quote!(pub mod #name { #child })
        });
        quote!(#include #(#children)*)
    }
}
