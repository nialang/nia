// SPDX-License-Identifier: GPL-3.0-or-later
//! Declaration and ABI closure encoding for source-unit fingerprints.

use super::*;

impl Encoder<'_> {
    pub(super) fn declaration_membership(
        &mut self,
        declarations: &CodegenDeclarationMembership,
        target: nia_layout::TargetDataLayout,
    ) -> Result<(), nia_diagnostic::Diagnostic> {
        self.builder.write_u64(target.pointer_size);
        self.builder.write_u64(target.pointer_align);

        // Membership is already canonical and dependency-complete. Encoding
        // only these entries keeps unrelated foreign ABI edits from evicting
        // the unit while still covering every declaration codegen may inspect.
        self.len(declarations.structs.len());
        for &def_id in &declarations.structs {
            let Some(item) = self.index.struct_item(def_id) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing struct {def_id:?}"
                )));
            };
            self.aggregate(item.into());
            self.optional_struct_layout(self.index.struct_layout(item.def_id));
        }
        self.len(declarations.struct_instances.len());
        for key in &declarations.struct_instances {
            let Some(item) = self
                .index
                .struct_instance(key.def_id, &key.args, &key.const_args)
            else {
                return Err(missing_declaration(
                    "declaration membership references missing struct instance",
                ));
            };
            self.aggregate_instance(item.into());
            self.optional_struct_layout(self.index.struct_instance_layout(
                item.def_id,
                &item.args,
                &item.const_args,
            ));
        }
        self.len(declarations.enums.len());
        for &id in &declarations.enums {
            let Some(item) = self.index.enum_item(id) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing enum {id:?}"
                )));
            };
            self.enum_declaration(item);
            self.enum_layout(self.index.enum_layout(id));
        }
        self.len(declarations.enum_instances.len());
        for &(id, ty) in &declarations.enum_instances {
            self.ty(ty);
            self.enum_layout(self.index.enum_layout_for_type(id, ty));
        }
        self.len(declarations.unions.len());
        for &def_id in &declarations.unions {
            let Some(item) = self.index.union_item(def_id) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing union {def_id:?}"
                )));
            };
            self.aggregate(item.into());
            self.optional_struct_layout(self.index.union_layout(item.def_id));
        }
        self.len(declarations.union_instances.len());
        for key in &declarations.union_instances {
            let Some(item) = self
                .index
                .union_instance(key.def_id, &key.args, &key.const_args)
            else {
                return Err(missing_declaration(
                    "declaration membership references missing union instance",
                ));
            };
            self.aggregate_instance(item.into());
            self.optional_struct_layout(self.index.union_instance_layout(
                item.def_id,
                &item.args,
                &item.const_args,
            ));
        }
        self.len(declarations.globals.len());
        for &def_id in &declarations.globals {
            let Some(item) = self.index.global(def_id) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing global {def_id:?}"
                )));
            };
            self.global_declaration(item);
        }
        self.len(declarations.global_instances.len());
        for key in &declarations.global_instances {
            let Some(item) = self.index.global_instance(
                key.def_id,
                key.arg_module_id,
                &key.args,
                &key.const_args,
            ) else {
                return Err(missing_declaration(
                    "declaration membership references missing global instance",
                ));
            };
            self.global_instance_declaration(item);
        }
        self.len(declarations.functions.len());
        for &def_id in &declarations.functions {
            let Some(item) = self.index.function(def_id) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing function {def_id:?}"
                )));
            };
            self.function_declaration(item);
        }
        self.len(declarations.function_instances.len());
        for key in &declarations.function_instances {
            let Some(item) = self.index.function_instance(
                key.def_id,
                key.arg_module_id,
                key.self_arg,
                &key.args,
                &key.const_args,
            ) else {
                return Err(missing_declaration(
                    "declaration membership references missing function instance",
                ));
            };
            self.function_instance_declaration(item);
        }
        self.len(declarations.vtables.len());
        for key in &declarations.vtables {
            let Some(item) = self.index.trait_object_vtable(key) else {
                return Err(missing_declaration(format!(
                    "declaration membership references missing vtable {key:?}"
                )));
            };
            self.trait_object_vtable_declaration(item);
        }
        Ok(())
    }

    // Variant identity alone cannot describe the constant embedded in a
    // constructor or comparison. A same-size edit can also change the type
    // of a payload load or the signedness of a cast.
    fn enum_declaration(&mut self, item: &BackendEnum) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.symbols(&item.generics);
        self.symbols(&item.const_generics);
        self.ty(item.backing_type);
        self.len(item.variants.len());
        for variant in &item.variants {
            self.global_def(variant.def_id);
            self.symbol(variant.name);
            self.bool(variant.value.is_some());
            if let Some(value) = variant.value {
                self.u128(value as u128);
            }
            match &variant.payload {
                BackendEnumVariantPayload::Unit => self.tag(0),
                BackendEnumVariantPayload::Tuple(types) => {
                    self.tag(1);
                    self.types(types);
                }
                BackendEnumVariantPayload::Named(fields) => {
                    self.tag(2);
                    self.fields(fields);
                }
            }
        }
    }

    fn enum_layout(&mut self, layout: Option<&nia_layout::EnumLayout>) {
        self.bool(layout.is_some());
        let Some(layout) = layout else { return };
        self.type_layout(&layout.layout);
        self.type_layout(&layout.tag);
        self.bool(layout.payload_offset.is_some());
        if let Some(offset) = layout.payload_offset {
            self.builder.write_u64(offset);
        }
        self.len(layout.variants.len());
        for variant in &layout.variants {
            self.builder.write_u64(variant.def_id.0);
            self.type_layout(&variant.payload);
            self.len(variant.fields.len());
            for field in &variant.fields {
                self.bool(field.def_id.is_some());
                if let Some(id) = field.def_id {
                    self.builder.write_u64(id.0);
                }
                self.builder.write_u64(field.offset);
                self.type_layout(&field.layout);
            }
        }
    }

    fn global_declaration(&mut self, item: &BackendGlobal) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.linkage(&item.linkage);
        self.ty(item.ty);
        self.bool(item.is_let);
    }

    fn global_instance_declaration(&mut self, item: &BackendGlobalInstance) {
        self.global_def(item.def_id);
        self.builder.write_str(&item.symbol);
        self.ty(item.ty);
        self.bool(item.is_let);
    }

    fn function_declaration(&mut self, item: &BackendFunction) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.linkage(&item.linkage);
        self.declaration_params(&item.params);
        self.ty(item.return_type);
        self.bool(item.is_variadic);
        self.function_attributes(&item.attributes);
    }

    fn function_instance_declaration(&mut self, item: &BackendFunctionInstance) {
        self.global_def(item.def_id);
        self.builder.write_str(&item.symbol);
        self.declaration_params(&item.params);
        self.ty(item.return_type);
        self.linkage(&item.linkage);
        self.bool(item.is_variadic);
        self.function_attributes(&item.attributes);
    }

    fn declaration_params(&mut self, params: &[BackendParam]) {
        self.len(params.len());
        for param in params {
            self.ty(param.passing_ty);
        }
    }

    fn trait_object_vtable_declaration(&mut self, item: &BackendTraitObjectVtable) {
        self.ty(item.key.self_ty);
        self.ty(item.key.object_ty);
        self.len(item.entries.len());
    }
}

fn missing_declaration(message: impl Into<String>) -> nia_diagnostic::Diagnostic {
    nia_diagnostic::Diagnostic::internal_error_at(
        nia_diagnostic::codes::INVALID_BACKEND_IR,
        nia_span::Span::default(),
        message,
    )
}
