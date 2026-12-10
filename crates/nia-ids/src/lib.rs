// SPDX-License-Identifier: GPL-3.0-or-later
//! Session-local semantic handles and the canonical builtin registry.
//!
//! Module and type handles carry an owner so values from independent compiler
//! sessions cannot alias. They are not persistence identities: persisted
//! products remap stable module/source keys into fresh handles. Builtin enums,
//! names, descriptors, and exhaustive `ALL` lists live here as one registry so
//! resolution, checking, const evaluation, and cache codecs share one domain.
//!
//! The typed ids (`ModuleId`, `DefId`, `LocalId`, `InternedTyId`,
//! `GlobalDefId`) store no semantic tables and carry no filesystem, parser, or
//! diagnostic responsibility. A type handle exposes its session owner but no
//! semantic interpretation; the type store owns that.

use nia_node_id::{NodePosition, SyntaxKind, VersionedNodeKey};
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Session-local identity of one loaded module.
///
/// The owner and generation prevent handles from independent compiler
/// sessions or allocator forks from comparing equal by local index alone.
pub struct ModuleId {
    owner: u32,
    index: u32,
    generation: u32,
}

impl std::fmt::Debug for ModuleId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("ModuleId")
            .field(&self.index)
            .finish()
    }
}

impl ModuleId {
    /// Returns the index assigned by this module's allocator.
    pub const fn local_index(self) -> u32 {
        self.index
    }
}

#[derive(Debug)]
/// Allocates module identities within one compiler session owner.
pub struct ModuleIdAllocator {
    owner: u32,
    next_index: AtomicU32,
}

impl Clone for ModuleIdAllocator {
    fn clone(&self) -> Self {
        Self {
            owner: self.owner,
            next_index: AtomicU32::new(self.next_index.load(Ordering::Relaxed)),
        }
    }
}

impl ModuleIdAllocator {
    /// Creates an allocator with a fresh session owner identity.
    pub fn new() -> nia_ice::IceResult<Self> {
        static NEXT_OWNER: AtomicU32 = AtomicU32::new(1);
        let owner = NEXT_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |owner| {
                owner.checked_add(1)
            })
            .map_err(|_| nia_ice::Ice::new("module owner identity space exhausted"))?;
        Ok(Self {
            owner,
            next_index: AtomicU32::new(0),
        })
    }

    /// Allocates the next module identity from this session.
    pub fn allocate(&self) -> nia_ice::IceResult<ModuleId> {
        static NEXT_GENERATION: AtomicU32 = AtomicU32::new(1);
        let index = self
            .next_index
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |index| {
                index.checked_add(1)
            })
            .map_err(|_| nia_ice::Ice::new("module identity space exhausted"))?;
        let generation = NEXT_GENERATION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |generation| {
                generation.checked_add(1)
            })
            .map_err(|_| nia_ice::Ice::new("module generation identity space exhausted"))?;
        Ok(ModuleId {
            owner: self.owner,
            index,
            generation,
        })
    }
}

impl PartialEq for ModuleIdAllocator {
    fn eq(&self, other: &Self) -> bool {
        self.owner == other.owner
    }
}

impl Eq for ModuleIdAllocator {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Identity of a definition within its owning module.
pub struct DefId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Definition identity qualified by its owning module.
pub struct GlobalDefId {
    /// Module containing the definition.
    pub module_id: ModuleId,
    /// Definition slot within the module.
    pub def_id: DefId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Identity of a trait implementation in semantic products.
pub struct TraitImplId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Source-backed identity of a const expression, independent of lowering order.
///
/// Synthetic identities are reserved for compiler-created semantic fixtures.
pub enum ConstExprId {
    /// Expression identified by its parsed source syntax node.
    Syntax(VersionedNodeKey),
    /// Compiler-created expression identity without a source syntax node.
    Synthetic(u32),
}

impl ConstExprId {
    /// Creates a source-backed identity from an AST expression locator.
    pub fn from_syntax(node: VersionedNodeKey) -> Self {
        Self::Syntax(node)
    }

    /// Creates an identity for compiler-generated expressions.
    #[doc(hidden)]
    pub const fn synthetic(index: u32) -> Self {
        Self::Synthetic(index)
    }

    /// Returns a deterministic source-site label within the owning module.
    ///
    /// The label deliberately excludes source revision so generated symbols
    /// remain stable across edits at the same syntax site.
    pub fn stable_label(&self) -> String {
        fn path_label(path: &nia_node_id::NodeChildPath) -> String {
            path.steps()
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join("_")
        }

        match self {
            Self::Syntax(node) => {
                let kind = match node.kind() {
                    SyntaxKind::Module => 0,
                    SyntaxKind::Item => 1,
                    SyntaxKind::Stmt => 2,
                    SyntaxKind::Expr => 3,
                    SyntaxKind::Type => 4,
                    SyntaxKind::Pattern => 5,
                    SyntaxKind::Param => 6,
                    SyntaxKind::Syntax => 7,
                    SyntaxKind::Token => 8,
                };
                let position = match node.position() {
                    NodePosition::Span(span) => format!("span_{}_{}", span.start, span.end),
                    NodePosition::ChildPath(path) => format!("path_{}", path_label(path)),
                    NodePosition::ChildPathRange { start, end } => {
                        format!("range_{}_{}", path_label(start), path_label(end))
                    }
                };
                format!("kind_{kind}_{position}")
            }
            Self::Synthetic(index) => format!("synthetic_{index}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Const-expression identity qualified by its owning module.
pub struct GlobalConstExprId {
    /// Module containing the expression.
    pub module_id: ModuleId,
    /// Source syntax site or compiler-generated identity.
    pub const_expr_id: ConstExprId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Identity of a local binding within one resolved body.
pub struct LocalId(pub u32);

/// Stable semantic identity for an anonymous closure state within a function.
///
/// The owner identifies the containing source function and the ordinal is
/// assigned by deterministic body traversal. It is intentionally distinct
/// from a function definition id: a closure has state and an eventual entry
/// function, but is not itself a source-level item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClosureId {
    /// Function that owns the closure state.
    pub owner: GlobalDefId,
    /// Deterministic ordinal in the owner's body traversal.
    pub ordinal: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Slot index in a session-local type store.
pub struct TypeStoreIndex(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Identity of a type store session.
pub struct TypeStoreId(u32);

impl TypeStoreId {
    #[doc(hidden)]
    pub fn fresh() -> nia_ice::IceResult<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};

        static NEXT_TYPE_STORE_ID: AtomicU32 = AtomicU32::new(1);
        let index = NEXT_TYPE_STORE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |index| {
                index.checked_add(1)
            })
            .map_err(|_| nia_ice::Ice::new("type store identity space exhausted"))?;
        Ok(Self(index))
    }
}

impl TypeStoreIndex {
    #[doc(hidden)]
    pub const fn from_store_index(index: u32) -> Self {
        Self(index)
    }

    /// Returns the numeric slot index.
    pub const fn index(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// Type identity qualified by the store that owns its slot.
pub struct InternedTyId {
    /// Owning type-store session.
    pub store_id: TypeStoreId,
    /// Slot within the owning store.
    pub index: TypeStoreIndex,
}

impl InternedTyId {
    /// Creates a qualified type identity from a store and slot.
    pub const fn new(store_id: TypeStoreId, index: TypeStoreIndex) -> Self {
        Self { store_id, index }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
/// Visibility level assigned to a source declaration.
pub enum Visibility {
    #[default]
    /// Visible only in the declaring scope.
    Private,
    /// Visible to the declaring module's supermodule.
    PublicSuper,
    /// Visible throughout the declaring module tree.
    PublicRoot,
    /// Visible to importing packages.
    Public,
}

/// An access check retains whether the declaration names an item or a module.
/// Private module names remain usable in descendants; private items do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessRestriction {
    /// Visibility of a value, type, or re-exporting directive.
    Item(ModuleId, Visibility),
    /// Visibility of a declared module namespace.
    Module(ModuleId, Visibility),
}

impl AccessRestriction {
    /// Declaring module and visibility, with a stable kind discriminator.
    pub fn ordering_key(self) -> (ModuleId, u8, u8) {
        match self {
            Self::Item(owner, visibility) => (owner, visibility as u8, 0),
            Self::Module(owner, visibility) => (owner, visibility as u8, 1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Identity of either a source-defined or builtin trait.
pub enum TraitId {
    /// Source trait definition.
    Source(GlobalDefId),
    /// Compiler-provided builtin trait.
    Builtin(BuiltinTrait),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Compiler-owned type names used by inline-assembly interfaces.
pub enum BuiltinType {
    /// Assembly configuration record type.
    AsmConfig,
    /// Assembly input record type.
    AsmInputs,
    /// Assembly output record type.
    AsmOutputs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Primitive type anchors recognized by semantic type lookup.
pub enum BuiltinTypeAnchor {
    /// Signed 8-bit integer.
    I8,
    /// Signed 16-bit integer.
    I16,
    /// Signed 32-bit integer.
    I32,
    /// Signed 64-bit integer.
    I64,
    /// Signed 128-bit integer.
    I128,
    /// Signed pointer-sized integer.
    Isize,
    /// Unsigned 8-bit integer.
    U8,
    /// Unsigned 16-bit integer.
    U16,
    /// Unsigned 32-bit integer.
    U32,
    /// Unsigned 64-bit integer.
    U64,
    /// Unsigned 128-bit integer.
    U128,
    /// Unsigned pointer-sized integer.
    Usize,
    /// 32-bit floating-point value.
    F32,
    /// 64-bit floating-point value.
    F64,
    /// Boolean value.
    Bool,
    /// Unicode scalar value.
    Char,
    /// Never-returning type.
    Never,
}

impl BuiltinType {
    /// All builtin assembly record types in stable order.
    pub const ALL: [Self; 3] = [Self::AsmConfig, Self::AsmInputs, Self::AsmOutputs];

    /// Parses a source-level builtin type name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "AsmConfig" => Some(Self::AsmConfig),
            "AsmInputs" => Some(Self::AsmInputs),
            "AsmOutputs" => Some(Self::AsmOutputs),
            _ => None,
        }
    }

    /// Returns the canonical source-level name.
    pub fn name(self) -> &'static str {
        match self {
            Self::AsmConfig => "AsmConfig",
            Self::AsmInputs => "AsmInputs",
            Self::AsmOutputs => "AsmOutputs",
        }
    }
}

impl BuiltinTypeAnchor {
    /// All primitive anchors in canonical registry order.
    pub const ALL: [Self; 17] = [
        Self::I8,
        Self::I16,
        Self::I32,
        Self::I64,
        Self::I128,
        Self::Isize,
        Self::U8,
        Self::U16,
        Self::U32,
        Self::U64,
        Self::U128,
        Self::Usize,
        Self::F32,
        Self::F64,
        Self::Bool,
        Self::Char,
        Self::Never,
    ];

    /// Parses a primitive type spelling.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "i8" => Some(Self::I8),
            "i16" => Some(Self::I16),
            "i32" => Some(Self::I32),
            "i64" => Some(Self::I64),
            "i128" => Some(Self::I128),
            "isize" => Some(Self::Isize),
            "u8" => Some(Self::U8),
            "u16" => Some(Self::U16),
            "u32" => Some(Self::U32),
            "u64" => Some(Self::U64),
            "u128" => Some(Self::U128),
            "usize" => Some(Self::Usize),
            "f32" => Some(Self::F32),
            "f64" => Some(Self::F64),
            "bool" => Some(Self::Bool),
            "char" => Some(Self::Char),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// Returns the canonical primitive type spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::Isize => "isize",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Bool => "bool",
            Self::Char => "char",
            Self::Never => "never",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Builtin operator, memory, iteration, and marker trait identity.
pub enum BuiltinTrait {
    /// Addition operator.
    Add,
    /// Subtraction operator.
    Sub,
    /// Multiplication operator.
    Mul,
    /// Division operator.
    Div,
    /// Remainder operator.
    Rem,
    /// Numeric negation operator.
    Neg,
    /// Boolean negation operator.
    Not,
    /// Bitwise complement operator.
    BitNot,
    /// Bitwise AND operator.
    BitAnd,
    /// Bitwise OR operator.
    BitOr,
    /// Bitwise XOR operator.
    BitXor,
    /// Left-shift operator.
    Shl,
    /// Right-shift operator.
    Shr,
    /// Equality comparison operator.
    Eq,
    /// Ordering comparison operator family.
    Ord,
    /// Sized-type marker trait.
    Sized,
    /// Unsized-type marker trait.
    Unsized,
    /// Immutable dereference trait.
    Deref,
    /// Mutable dereference trait.
    DerefMut,
    /// Immutable indexing trait.
    Index,
    /// Mutable indexing trait.
    IndexMut,
    /// Immutable slicing trait.
    Slice,
    /// Mutable slicing trait.
    SliceMut,
    /// Iterable collection protocol trait.
    Iterable,
    /// Iterator protocol trait.
    Iterator,
    /// SIMD vector trait.
    Simd,
    /// SIMD mask trait.
    SimdMask,
    /// Error conversion protocol used by postfix propagation.
    IntoError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Builtin value-producing operation identity.
pub enum ValueBuiltin {
    /// Constructs an error value.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Builtin compile-time target configuration value.
pub enum BuiltinConstValue {
    /// Target architecture name.
    TargetArch,
    /// Target vendor name.
    TargetVendor,
    /// Target operating-system name.
    TargetOs,
    /// Target environment name.
    TargetEnv,
    /// Target endianness name.
    TargetEndian,
    /// Target pointer width in bits.
    TargetPointerWidth,
}

/// Declares the builtin functions from one table.
///
/// Each row gives the variant, its serialized tag, its source name,
/// whether const evaluation can run it, and, for a value builtin that lowers
/// to an intrinsic expression, the intrinsic operation. Tags are persistent:
/// never renumber a row, and never reuse a removed row's tag.
macro_rules! builtin_functions {
    (@intrinsic) => { None };
    (@intrinsic $op:ident) => { Some(IntrinsicOp::$op) };
    ($(
        $(#[doc = $doc:literal])*
        $variant:ident = $tag:literal, $name:literal, const_capable: $const_capable:literal
            $(, intrinsic: $intrinsic:ident)?;
    )*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        /// Builtin function and memory-operation identity.
        pub enum BuiltinFunction {
            $($(#[doc = $doc])* $variant,)*
        }

        impl BuiltinFunction {
            const COUNT: usize = [$($tag),*].len();

            /// All builtin functions in canonical registry order.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$variant),*];

            /// Returns the tag that identifies this builtin in serialized
            /// signatures.
            pub const fn stable_tag(self) -> u8 {
                match self {
                    $(Self::$variant => $tag,)*
                }
            }

            /// Resolves a serialized tag without relying on registry order.
            pub const fn from_stable_tag(tag: u8) -> Option<Self> {
                match tag {
                    $($tag => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// Parses a canonical builtin function name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// Returns the canonical source-level function name.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// Reports whether this operation is valid during const
            /// evaluation.
            pub const fn is_const_capable(self) -> bool {
                match self {
                    $(Self::$variant => $const_capable,)*
                }
            }

            /// Whether the compiler gives each call its own result type
            /// rather than the declared one: the byte array of `embed`, or
            /// the vector of `shuffle`, whose lane count is the number of
            /// indices. The declared result type is a placeholder, so it
            /// must not drive generic inference.
            pub const fn specializes_return_type(self) -> bool {
                matches!(self, Self::Embed | Self::Shuffle)
            }

            /// The intrinsic operation a call to this builtin lowers to, if
            /// it lowers to an intrinsic expression.
            pub const fn intrinsic(self) -> Option<IntrinsicOp> {
                match self {
                    $(Self::$variant => builtin_functions!(@intrinsic $($intrinsic)?),)*
                }
            }
        }
    };
}

builtin_functions! {
    /// Constructs a compile-time error value.
    ConstError = 1, "error", const_capable: true;
    /// Triggers a compile-time trap.
    Trap = 2, "trap", const_capable: true;
    /// Computes the size of a type.
    SizeOf = 3, "size", const_capable: true;
    /// Computes the alignment of a type.
    AlignOf = 4, "align", const_capable: true;
    /// Computes a field offset.
    Offset = 5, "offset", const_capable: true;
    /// Inline assembly operation.
    Asm = 6, "asm", const_capable: false;
    /// Copies a memory range.
    MemCopy = 7, "memcpy", const_capable: false;
    /// Moves a memory range.
    MemMove = 8, "memmove", const_capable: false;
    /// Fills a memory range.
    MemSet = 9, "memset", const_capable: false;
    /// Performs an unaligned load.
    LoadUnaligned = 10, "loadUnaligned", const_capable: false, intrinsic: LoadUnaligned;
    /// Constructs a SIMD value from one lane.
    Splat = 11, "splat", const_capable: true, intrinsic: Splat;
    /// Extracts one SIMD lane.
    Extract = 12, "extract", const_capable: true, intrinsic: ExtractElement;
    /// Inserts one SIMD lane.
    Insert = 13, "insert", const_capable: true, intrinsic: InsertElement;
    /// Builds a SIMD mask from a value.
    Bitmask = 14, "bitmask", const_capable: true, intrinsic: Bitmask;
    /// Counts trailing zero bits.
    Ctz = 15, "ctz", const_capable: true, intrinsic: Ctz;
    /// Counts leading zero bits.
    Clz = 16, "clz", const_capable: true, intrinsic: Clz;
    /// Counts set bits.
    Popcount = 17, "popcount", const_capable: true, intrinsic: Popcount;
    /// Performs an atomic load.
    AtomicLoad = 18, "atomicLoad", const_capable: false;
    /// Performs an atomic store.
    AtomicStore = 19, "atomicStore", const_capable: false;
    /// Performs an atomic read-modify-write operation.
    AtomicRmw = 20, "atomicRmw", const_capable: false;
    /// Performs a strong compare-and-exchange.
    CmpxchgStrong = 21, "cmpxchgStrong", const_capable: false;
    /// Performs a weak compare-and-exchange.
    CmpxchgWeak = 22, "cmpxchgWeak", const_capable: false;
    /// Issues an atomic fence.
    Fence = 23, "fence", const_capable: false;
    /// Embeds an external resource.
    Embed = 24, "embed", const_capable: true;
    /// Converts a Unicode scalar value.
    CharFromU32 = 25, "charFromU32", const_capable: true;
    /// Returns the length of a slice.
    SliceLen = 26, "sliceLen", const_capable: true;
    /// Returns the lexical or forwarded caller source location.
    CallerLocation = 27, "callerLocation", const_capable: true;
    /// Adds integers, clamping the result to the type's range.
    SaturatingAdd = 28, "saturatingAdd", const_capable: true, intrinsic: SaturatingAdd;
    /// Subtracts integers, clamping the result to the type's range.
    SaturatingSub = 29, "saturatingSub", const_capable: true, intrinsic: SaturatingSub;
    /// Selects lanes from two vectors by compile-time indices.
    Shuffle = 30, "shuffle", const_capable: true, intrinsic: Shuffle;
    /// Looks up bytes of a 16-byte table by run-time indices.
    Lookup16 = 31, "lookup16", const_capable: true, intrinsic: Lookup16;
    /// Adds integers modulo two to the power of their width.
    WrappingAdd = 32, "wrappingAdd", const_capable: true, intrinsic: WrappingAdd;
    /// Subtracts integers modulo two to the power of their width.
    WrappingSub = 33, "wrappingSub", const_capable: true, intrinsic: WrappingSub;
    /// Multiplies integers modulo two to the power of their width.
    WrappingMul = 34, "wrappingMul", const_capable: true, intrinsic: WrappingMul;
    /// Shifts an integer left, discarding the bits shifted out.
    TruncatingShl = 35, "truncatingShl", const_capable: true, intrinsic: TruncatingShl;
    /// Returns the calling module's package identity from its `nia.toml`.
    CurrentPackage = 36, "currentPackage", const_capable: true;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// A value-producing compiler intrinsic in typed and function IR.
///
/// An intrinsic expression holds the operation and its operands; its result
/// type is the expression's own type. Every operand is evaluated, left to
/// right, before the operation, so code that only visits subexpressions treats
/// all intrinsics alike. What an operation means, its operand and result
/// types and its effects, is decided by `match` on the operation in type
/// checking, lowering, validation, and code generation.
pub enum IntrinsicOp {
    /// Reads the result type from a byte address with no alignment
    /// requirement. Operands: the `&u8` or `&mut u8` address.
    LoadUnaligned,
    /// A vector with every lane set to the operand. Operands: the lane value.
    Splat,
    /// One lane of a vector. Operands: the vector, the lane index.
    ExtractElement,
    /// A copy of a vector with one lane replaced. Operands: the vector, the
    /// lane index, the lane value.
    InsertElement,
    /// A `bool` vector packed into the narrowest unsigned integer with a bit
    /// per lane, lane 0 in the lowest bit. Operands: the mask vector.
    Bitmask,
    /// Trailing zero bits. Operands: the integer.
    Ctz,
    /// Leading zero bits. Operands: the integer.
    Clz,
    /// Set bits. Operands: the integer.
    Popcount,
    /// The sum clamped to the type's range, lane by lane for a vector.
    /// Operands: two integers or integer vectors of the result type.
    SaturatingAdd,
    /// The difference clamped to the type's range, lane by lane for a
    /// vector. Operands: two integers or integer vectors of the result type.
    SaturatingSub,
    /// A vector of lanes chosen from two vectors. Operands: the two vectors
    /// of one type with `L` lanes, then one constant `usize` lane index per
    /// result lane; an index below `L` selects that lane of the first vector
    /// and an index from `L` to `2L - 1` the lane `index - L` of the second.
    Shuffle,
    /// A `u8x16` whose lane `i` is lane `indices[i]` of `table`, or 0 when
    /// that index is 16 or more. Operands: the table, the indices, both
    /// `u8x16`.
    Lookup16,
    /// The sum modulo two to the power of the width, lane by lane for a
    /// vector. Operands: two integers or integer vectors of the result type.
    WrappingAdd,
    /// The difference modulo two to the power of the width, lane by lane for
    /// a vector. Operands: two integers or integer vectors of the result type.
    WrappingSub,
    /// The product modulo two to the power of the width, lane by lane for a
    /// vector. Operands: two integers or integer vectors of the result type.
    WrappingMul,
    /// The value shifted left with the bits shifted out discarded, lane by
    /// lane for a vector. A count that is negative or not below the width
    /// traps, as for `<<`. Operands: the value and the count, both of the
    /// result type.
    TruncatingShl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// How many operands an intrinsic operation takes.
pub enum IntrinsicArity {
    /// Exactly this many operands.
    Exactly(usize),
    /// This many operands or more.
    AtLeast(usize),
}

impl IntrinsicArity {
    /// Whether an operation with this arity can take `count` operands.
    pub const fn accepts(self, count: usize) -> bool {
        match self {
            Self::Exactly(expected) => count == expected,
            Self::AtLeast(minimum) => count >= minimum,
        }
    }
}

impl std::fmt::Display for IntrinsicArity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exactly(count) => write!(f, "{count} operand(s)"),
            Self::AtLeast(count) => write!(f, "at least {count} operand(s)"),
        }
    }
}

impl IntrinsicOp {
    /// How many operands the operation takes.
    pub const fn arity(self) -> IntrinsicArity {
        match self {
            Self::LoadUnaligned
            | Self::Splat
            | Self::Bitmask
            | Self::Ctz
            | Self::Clz
            | Self::Popcount => IntrinsicArity::Exactly(1),
            Self::ExtractElement
            | Self::SaturatingAdd
            | Self::SaturatingSub
            | Self::WrappingAdd
            | Self::WrappingSub
            | Self::WrappingMul
            | Self::TruncatingShl
            | Self::Lookup16 => IntrinsicArity::Exactly(2),
            Self::InsertElement => IntrinsicArity::Exactly(3),
            Self::Shuffle => IntrinsicArity::AtLeast(3),
        }
    }

    /// Whether the operation reads memory. Such an operation cannot be
    /// removed or reordered as if it were a pure computation on its operands.
    pub const fn reads_memory(self) -> bool {
        matches!(self, Self::LoadUnaligned)
    }

    /// A stable tag for fingerprints; it never changes for an operation.
    pub const fn stable_tag(self) -> u8 {
        match self {
            Self::LoadUnaligned => 1,
            Self::Splat => 2,
            Self::ExtractElement => 3,
            Self::InsertElement => 4,
            Self::Bitmask => 5,
            Self::Ctz => 6,
            Self::Clz => 7,
            Self::Popcount => 8,
            Self::SaturatingAdd => 9,
            Self::SaturatingSub => 10,
            Self::Shuffle => 11,
            Self::Lookup16 => 12,
            Self::WrappingAdd => 13,
            Self::WrappingSub => 14,
            Self::WrappingMul => 15,
            Self::TruncatingShl => 16,
        }
    }

    /// The source-level builtin name, for diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::LoadUnaligned => "loadUnaligned",
            Self::Splat => "splat",
            Self::ExtractElement => "extract",
            Self::InsertElement => "insert",
            Self::Bitmask => "bitmask",
            Self::Ctz => "ctz",
            Self::Clz => "clz",
            Self::Popcount => "popcount",
            Self::SaturatingAdd => "saturatingAdd",
            Self::SaturatingSub => "saturatingSub",
            Self::Shuffle => "shuffle",
            Self::Lookup16 => "lookup16",
            Self::WrappingAdd => "wrappingAdd",
            Self::WrappingSub => "wrappingSub",
            Self::WrappingMul => "wrappingMul",
            Self::TruncatingShl => "truncatingShl",
        }
    }
}

impl ValueBuiltin {
    /// All value-producing builtins in canonical order.
    pub const ALL: [Self; 1] = [Self::Error];

    /// Parses a canonical value-builtin name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Returns the canonical source-level name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
        }
    }
}

impl BuiltinConstValue {
    /// Returns the package-metadata ABI tag for this builtin constant.
    pub const fn stable_tag(self) -> u32 {
        match self {
            Self::TargetArch => 1,
            Self::TargetVendor => 2,
            Self::TargetOs => 3,
            Self::TargetEnv => 4,
            Self::TargetEndian => 6,
            Self::TargetPointerWidth => 7,
        }
    }

    /// Resolves a package-metadata ABI tag without relying on registry order.
    pub const fn from_stable_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::TargetArch),
            2 => Some(Self::TargetVendor),
            3 => Some(Self::TargetOs),
            4 => Some(Self::TargetEnv),
            // Tag 5 named the retired `target.abi` value; it is never reused.
            6 => Some(Self::TargetEndian),
            7 => Some(Self::TargetPointerWidth),
            _ => None,
        }
    }

    /// All target configuration values in canonical registry order.
    pub const ALL: [Self; 6] = [
        Self::TargetArch,
        Self::TargetVendor,
        Self::TargetOs,
        Self::TargetEnv,
        Self::TargetEndian,
        Self::TargetPointerWidth,
    ];

    /// Parses a dotted target configuration name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "target.arch" => Some(Self::TargetArch),
            "target.vendor" => Some(Self::TargetVendor),
            "target.os" => Some(Self::TargetOs),
            "target.env" => Some(Self::TargetEnv),
            "target.endian" => Some(Self::TargetEndian),
            "target.pointerWidth" => Some(Self::TargetPointerWidth),
            _ => None,
        }
    }

    /// Returns the canonical dotted configuration name.
    pub fn name(self) -> &'static str {
        match self {
            Self::TargetArch => "target.arch",
            Self::TargetVendor => "target.vendor",
            Self::TargetOs => "target.os",
            Self::TargetEnv => "target.env",
            Self::TargetEndian => "target.endian",
            Self::TargetPointerWidth => "target.pointerWidth",
        }
    }

    /// Returns the final item component used by field lookup.
    pub fn item_name(self) -> &'static str {
        match self {
            Self::TargetArch => "arch",
            Self::TargetVendor => "vendor",
            Self::TargetOs => "os",
            Self::TargetEnv => "env",
            Self::TargetEndian => "endian",
            Self::TargetPointerWidth => "pointerWidth",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Type-layout query builtin identity.
pub enum LayoutBuiltin {
    /// Queries the size of a type.
    Size,
    /// Queries the alignment of a type.
    Align,
}

impl LayoutBuiltin {
    /// All layout builtins in canonical order.
    pub const ALL: [Self; 2] = [Self::Size, Self::Align];

    /// Parses a canonical layout builtin name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "size" => Some(Self::Size),
            "align" => Some(Self::Align),
            _ => None,
        }
    }

    /// Returns the canonical source-level name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Align => "align",
        }
    }

    /// Returns the package-metadata ABI tag for this layout builtin.
    pub const fn stable_tag(self) -> u32 {
        match self {
            Self::Size => 1,
            Self::Align => 2,
        }
    }

    /// Resolves a package-metadata ABI tag without relying on registry order.
    pub const fn from_stable_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::Size),
            2 => Some(Self::Align),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Required method identity for a builtin trait.
pub enum BuiltinTraitMethod {
    /// Addition method.
    Add,
    /// Subtraction method.
    Sub,
    /// Multiplication method.
    Mul,
    /// Division method.
    Div,
    /// Remainder method.
    Rem,
    /// Numeric negation method.
    Neg,
    /// Boolean negation method.
    Not,
    /// Bitwise complement method.
    BitNot,
    /// Bitwise AND method.
    BitAnd,
    /// Bitwise OR method.
    BitOr,
    /// Bitwise XOR method.
    BitXor,
    /// Left-shift method.
    Shl,
    /// Right-shift method.
    Shr,
    /// Equality method.
    Eq,
    /// Inequality method.
    Ne,
    /// Less-than comparison method.
    Lt,
    /// Less-than-or-equal comparison method.
    Le,
    /// Greater-than comparison method.
    Gt,
    /// Greater-than-or-equal comparison method.
    Ge,
    /// Immutable dereference method.
    Deref,
    /// Mutable dereference method.
    DerefMut,
    /// Immutable indexing method.
    Index,
    /// Mutable indexing method.
    IndexMut,
    /// Immutable slicing method.
    Slice,
    /// Mutable slicing method.
    SliceMut,
    /// Iterable protocol method.
    IterableIter,
    /// Iterator protocol method.
    IteratorNext,
    /// Error conversion method used by postfix propagation.
    IntoError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Receiver passing mode required by a builtin trait method.
pub enum ReceiverKind {
    /// Read-only reference receiver.
    RefReadOnly,
    /// Writable reference receiver.
    Ref,
    /// By-value receiver.
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Associated type identity declared by a builtin trait.
pub enum BuiltinAssociatedType {
    /// Operator result type.
    Output,
    /// Dereference target type.
    Target,
    /// Iterator item type.
    Item,
    /// Iterable iterator type.
    Iter,
    /// SIMD lane type.
    Lane,
    /// Integer a SIMD mask packs into, one bit per lane.
    Bits,
}

impl BuiltinAssociatedType {
    /// All builtin associated types in canonical order.
    pub const ALL: [Self; 6] = [
        Self::Output,
        Self::Target,
        Self::Item,
        Self::Iter,
        Self::Lane,
        Self::Bits,
    ];

    /// Parses a canonical associated-type name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Output" => Some(Self::Output),
            "Target" => Some(Self::Target),
            "Item" => Some(Self::Item),
            "Iter" => Some(Self::Iter),
            "Lane" => Some(Self::Lane),
            "Bits" => Some(Self::Bits),
            _ => None,
        }
    }

    /// Returns the canonical source-level name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Output => "Output",
            Self::Target => "Target",
            Self::Item => "Item",
            Self::Iter => "Iter",
            Self::Lane => "Lane",
            Self::Bits => "Bits",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Associated const identity declared by a builtin trait.
pub enum BuiltinAssociatedConst {
    /// SIMD lane count constant.
    Lanes,
}

impl BuiltinAssociatedConst {
    /// All builtin associated consts in canonical order.
    pub const ALL: [Self; 1] = [Self::Lanes];

    /// Parses a canonical associated-const name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Lanes" => Some(Self::Lanes),
            _ => None,
        }
    }

    /// Returns the canonical source-level name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Lanes => "Lanes",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// One builtin supertrait edge and its generic-argument policy.
pub struct BuiltinSupertrait {
    /// Supertrait identity.
    pub trait_id: BuiltinTrait,
    /// Whether the edge preserves the source trait arguments.
    pub preserves_trait_args: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Semantic signature metadata for one builtin trait method.
pub struct BuiltinTraitMethodDescriptor {
    /// Canonical method name.
    pub name: &'static str,
    /// Owning builtin trait.
    pub trait_id: BuiltinTrait,
    /// Total declared parameter count, including the receiver.
    pub param_count: usize,
    /// Ordinary receiver passing mode.
    pub receiver_kind: ReceiverKind,
    /// Receiver mode when the method is used as a place operation.
    pub place_receiver_kind: Option<ReceiverKind>,
    /// Whether the method represents a value operator.
    pub is_value_operator: bool,
    /// Whether the method operates on a writable place.
    pub is_place_method: bool,
    /// Whether the method receives its caller's source location, as a
    /// `@[trackCaller]` declaration does.
    pub tracks_caller: bool,
}

impl BuiltinTraitMethod {
    /// Returns the package-metadata ABI tag for this builtin trait method.
    pub const fn stable_tag(self) -> u32 {
        match self {
            Self::Add => 1,
            Self::Sub => 2,
            Self::Mul => 3,
            Self::Div => 4,
            Self::Rem => 5,
            Self::Neg => 6,
            Self::Not => 7,
            Self::BitNot => 8,
            Self::BitAnd => 9,
            Self::BitOr => 10,
            Self::BitXor => 11,
            Self::Shl => 12,
            Self::Shr => 13,
            Self::Eq => 14,
            Self::Ne => 15,
            Self::Lt => 16,
            Self::Le => 17,
            Self::Gt => 18,
            Self::Ge => 19,
            Self::Deref => 20,
            Self::DerefMut => 21,
            Self::Index => 22,
            Self::IndexMut => 23,
            Self::Slice => 24,
            Self::SliceMut => 25,
            Self::IterableIter => 26,
            Self::IteratorNext => 27,
            Self::IntoError => 28,
        }
    }

    /// Resolves a package-metadata ABI tag without relying on registry order.
    pub const fn from_stable_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::Add),
            2 => Some(Self::Sub),
            3 => Some(Self::Mul),
            4 => Some(Self::Div),
            5 => Some(Self::Rem),
            6 => Some(Self::Neg),
            7 => Some(Self::Not),
            8 => Some(Self::BitNot),
            9 => Some(Self::BitAnd),
            10 => Some(Self::BitOr),
            11 => Some(Self::BitXor),
            12 => Some(Self::Shl),
            13 => Some(Self::Shr),
            14 => Some(Self::Eq),
            15 => Some(Self::Ne),
            16 => Some(Self::Lt),
            17 => Some(Self::Le),
            18 => Some(Self::Gt),
            19 => Some(Self::Ge),
            20 => Some(Self::Deref),
            21 => Some(Self::DerefMut),
            22 => Some(Self::Index),
            23 => Some(Self::IndexMut),
            24 => Some(Self::Slice),
            25 => Some(Self::SliceMut),
            26 => Some(Self::IterableIter),
            27 => Some(Self::IteratorNext),
            28 => Some(Self::IntoError),
            _ => None,
        }
    }

    /// All builtin trait methods in canonical registry order.
    pub const ALL: [Self; 28] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Rem,
        Self::Neg,
        Self::Not,
        Self::BitNot,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::Shl,
        Self::Shr,
        Self::Eq,
        Self::Ne,
        Self::Lt,
        Self::Le,
        Self::Gt,
        Self::Ge,
        Self::Deref,
        Self::DerefMut,
        Self::Index,
        Self::IndexMut,
        Self::Slice,
        Self::SliceMut,
        Self::IterableIter,
        Self::IteratorNext,
        Self::IntoError,
    ];

    const DESCRIPTORS: &'static [(Self, BuiltinTraitMethodDescriptor)] = &[
        (
            Self::Add,
            BuiltinTraitMethodDescriptor::value_operator("add", BuiltinTrait::Add, 2),
        ),
        (
            Self::Sub,
            BuiltinTraitMethodDescriptor::value_operator("sub", BuiltinTrait::Sub, 2),
        ),
        (
            Self::Mul,
            BuiltinTraitMethodDescriptor::value_operator("mul", BuiltinTrait::Mul, 2),
        ),
        (
            Self::Div,
            BuiltinTraitMethodDescriptor::value_operator("div", BuiltinTrait::Div, 2),
        ),
        (
            Self::Rem,
            BuiltinTraitMethodDescriptor::value_operator("rem", BuiltinTrait::Rem, 2),
        ),
        (
            Self::Neg,
            BuiltinTraitMethodDescriptor::value_operator("neg", BuiltinTrait::Neg, 1),
        ),
        (
            Self::Not,
            BuiltinTraitMethodDescriptor::value_operator("logicalNot", BuiltinTrait::Not, 1),
        ),
        (
            Self::BitNot,
            BuiltinTraitMethodDescriptor::value_operator("bitNot", BuiltinTrait::BitNot, 1),
        ),
        (
            Self::BitAnd,
            BuiltinTraitMethodDescriptor::value_operator("bitAnd", BuiltinTrait::BitAnd, 2),
        ),
        (
            Self::BitOr,
            BuiltinTraitMethodDescriptor::value_operator("bitOr", BuiltinTrait::BitOr, 2),
        ),
        (
            Self::BitXor,
            BuiltinTraitMethodDescriptor::value_operator("bitXor", BuiltinTrait::BitXor, 2),
        ),
        (
            Self::Shl,
            BuiltinTraitMethodDescriptor::value_operator("shl", BuiltinTrait::Shl, 2),
        ),
        (
            Self::Shr,
            BuiltinTraitMethodDescriptor::value_operator("shr", BuiltinTrait::Shr, 2),
        ),
        (
            Self::Eq,
            BuiltinTraitMethodDescriptor::value_operator("eq", BuiltinTrait::Eq, 2),
        ),
        (
            Self::Ne,
            BuiltinTraitMethodDescriptor::value_operator("ne", BuiltinTrait::Eq, 2),
        ),
        (
            Self::Lt,
            BuiltinTraitMethodDescriptor::value_operator("lt", BuiltinTrait::Ord, 2),
        ),
        (
            Self::Le,
            BuiltinTraitMethodDescriptor::value_operator("le", BuiltinTrait::Ord, 2),
        ),
        (
            Self::Gt,
            BuiltinTraitMethodDescriptor::value_operator("gt", BuiltinTrait::Ord, 2),
        ),
        (
            Self::Ge,
            BuiltinTraitMethodDescriptor::value_operator("ge", BuiltinTrait::Ord, 2),
        ),
        (
            Self::Deref,
            BuiltinTraitMethodDescriptor::place(
                "deref",
                BuiltinTrait::Deref,
                1,
                ReceiverKind::RefReadOnly,
                Some(ReceiverKind::RefReadOnly),
            ),
        ),
        (
            Self::DerefMut,
            BuiltinTraitMethodDescriptor::place(
                "derefMut",
                BuiltinTrait::DerefMut,
                1,
                ReceiverKind::Value,
                Some(ReceiverKind::Ref),
            ),
        ),
        (
            Self::Index,
            BuiltinTraitMethodDescriptor::place(
                "index",
                BuiltinTrait::Index,
                2,
                ReceiverKind::RefReadOnly,
                Some(ReceiverKind::RefReadOnly),
            ),
        ),
        (
            Self::IndexMut,
            BuiltinTraitMethodDescriptor::place(
                "indexMut",
                BuiltinTrait::IndexMut,
                2,
                ReceiverKind::Value,
                Some(ReceiverKind::Ref),
            ),
        ),
        (
            Self::Slice,
            BuiltinTraitMethodDescriptor::place(
                "slice",
                BuiltinTrait::Slice,
                2,
                ReceiverKind::RefReadOnly,
                None,
            ),
        ),
        (
            Self::SliceMut,
            BuiltinTraitMethodDescriptor::place(
                "sliceMut",
                BuiltinTrait::SliceMut,
                2,
                ReceiverKind::Ref,
                None,
            ),
        ),
        (
            Self::IterableIter,
            BuiltinTraitMethodDescriptor::method(
                "iter",
                BuiltinTrait::Iterable,
                1,
                ReceiverKind::RefReadOnly,
            ),
        ),
        (
            Self::IteratorNext,
            BuiltinTraitMethodDescriptor::place(
                "next",
                BuiltinTrait::Iterator,
                1,
                ReceiverKind::Ref,
                None,
            ),
        ),
        (
            Self::IntoError,
            BuiltinTraitMethodDescriptor::method(
                "intoError",
                BuiltinTrait::IntoError,
                1,
                ReceiverKind::Value,
            )
            .tracking_caller(),
        ),
    ];

    /// Returns the complete signature descriptor for this method.
    pub fn descriptor(self) -> BuiltinTraitMethodDescriptor {
        let index = match self {
            Self::Add => 0,
            Self::Sub => 1,
            Self::Mul => 2,
            Self::Div => 3,
            Self::Rem => 4,
            Self::Neg => 5,
            Self::Not => 6,
            Self::BitNot => 7,
            Self::BitAnd => 8,
            Self::BitOr => 9,
            Self::BitXor => 10,
            Self::Shl => 11,
            Self::Shr => 12,
            Self::Eq => 13,
            Self::Ne => 14,
            Self::Lt => 15,
            Self::Le => 16,
            Self::Gt => 17,
            Self::Ge => 18,
            Self::Deref => 19,
            Self::DerefMut => 20,
            Self::Index => 21,
            Self::IndexMut => 22,
            Self::Slice => 23,
            Self::SliceMut => 24,
            Self::IterableIter => 25,
            Self::IteratorNext => 26,
            Self::IntoError => 27,
        };
        Self::DESCRIPTORS[index].1
    }

    /// Parses a canonical trait-method name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::DESCRIPTORS
            .iter()
            .find_map(|(method, descriptor)| (descriptor.name == name).then_some(*method))
    }

    /// Returns the canonical method name.
    pub fn name(self) -> &'static str {
        self.descriptor().name
    }

    /// Returns the total declared parameter count, including the receiver.
    pub fn param_count(self) -> usize {
        self.descriptor().param_count
    }

    /// Returns the ordinary receiver passing mode.
    pub fn receiver_kind(self) -> ReceiverKind {
        self.descriptor().receiver_kind
    }

    /// Returns the receiver mode used for place operations, when applicable.
    pub fn place_receiver_kind(self) -> Option<ReceiverKind> {
        self.descriptor().place_receiver_kind
    }

    /// The receiver the method's std declaration states: its place receiver
    /// for a place operation, otherwise its ordinary receiver.
    pub fn declared_receiver_kind(self) -> ReceiverKind {
        self.place_receiver_kind()
            .unwrap_or_else(|| self.receiver_kind())
    }

    /// Returns the owning builtin trait identity.
    pub fn trait_id(self) -> BuiltinTrait {
        self.descriptor().trait_id
    }

    /// Reports whether this method is a value-level operator.
    pub fn is_value_operator(self) -> bool {
        self.descriptor().is_value_operator
    }

    /// Reports whether this method operates on a writable place.
    pub fn is_place_method(self) -> bool {
        self.descriptor().is_place_method
    }

    /// Whether this method receives its caller's source location; its std
    /// declaration is `@[trackCaller]` exactly when this holds.
    pub fn tracks_caller(self) -> bool {
        self.descriptor().tracks_caller
    }

    /// Whether the const evaluator has a representation for this intrinsic.
    ///
    /// The ordinary body checker still owns the type and trait obligations;
    /// this table only describes the second-stage operation capability.
    pub fn is_const_capable(self) -> bool {
        match self {
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Rem
            | Self::Neg
            | Self::Not
            | Self::BitNot
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::Shl
            | Self::Shr
            | Self::Eq
            | Self::Ne
            | Self::Lt
            | Self::Le
            | Self::Gt
            | Self::Ge
            | Self::Deref
            | Self::Index
            | Self::IndexMut
            | Self::Slice
            | Self::SliceMut
            | Self::IterableIter
            | Self::IteratorNext
            | Self::IntoError => true,
            Self::DerefMut => false,
        }
    }
}

impl ReceiverKind {
    /// Returns the package-metadata ABI tag for this receiver passing mode.
    pub const fn stable_tag(self) -> u32 {
        match self {
            Self::RefReadOnly => 1,
            Self::Ref => 2,
            Self::Value => 3,
        }
    }

    /// Resolves a package-metadata ABI tag without relying on registry order.
    pub const fn from_stable_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::RefReadOnly),
            2 => Some(Self::Ref),
            3 => Some(Self::Value),
            _ => None,
        }
    }
}

impl BuiltinTraitMethodDescriptor {
    const fn value_operator(
        name: &'static str,
        trait_id: BuiltinTrait,
        param_count: usize,
    ) -> Self {
        Self {
            name,
            trait_id,
            param_count,
            receiver_kind: ReceiverKind::Value,
            place_receiver_kind: None,
            is_value_operator: true,
            is_place_method: false,
            tracks_caller: false,
        }
    }

    const fn place(
        name: &'static str,
        trait_id: BuiltinTrait,
        param_count: usize,
        receiver_kind: ReceiverKind,
        place_receiver_kind: Option<ReceiverKind>,
    ) -> Self {
        Self {
            name,
            trait_id,
            param_count,
            receiver_kind,
            place_receiver_kind,
            is_value_operator: false,
            is_place_method: true,
            tracks_caller: false,
        }
    }

    const fn method(
        name: &'static str,
        trait_id: BuiltinTrait,
        param_count: usize,
        receiver_kind: ReceiverKind,
    ) -> Self {
        Self {
            name,
            trait_id,
            param_count,
            receiver_kind,
            place_receiver_kind: None,
            is_value_operator: false,
            is_place_method: false,
            tracks_caller: false,
        }
    }

    /// This method, receiving its caller's source location.
    const fn tracking_caller(self) -> Self {
        Self {
            tracks_caller: true,
            ..self
        }
    }
}

impl BuiltinTrait {
    /// Returns the package-metadata ABI tag for this builtin trait.
    pub const fn stable_tag(self) -> u32 {
        match self {
            Self::Add => 1,
            Self::Sub => 2,
            Self::Mul => 3,
            Self::Div => 4,
            Self::Rem => 5,
            Self::Neg => 6,
            Self::Not => 7,
            Self::BitNot => 8,
            Self::BitAnd => 9,
            Self::BitOr => 10,
            Self::BitXor => 11,
            Self::Shl => 12,
            Self::Shr => 13,
            Self::Eq => 14,
            Self::Ord => 15,
            Self::Sized => 16,
            Self::Unsized => 17,
            Self::Deref => 18,
            Self::DerefMut => 19,
            Self::Index => 20,
            Self::IndexMut => 21,
            Self::Slice => 22,
            Self::SliceMut => 23,
            Self::Iterable => 24,
            Self::Iterator => 25,
            Self::Simd => 26,
            Self::SimdMask => 27,
            Self::IntoError => 28,
        }
    }

    /// Resolves a package-metadata ABI tag without relying on registry order.
    pub const fn from_stable_tag(tag: u32) -> Option<Self> {
        match tag {
            1 => Some(Self::Add),
            2 => Some(Self::Sub),
            3 => Some(Self::Mul),
            4 => Some(Self::Div),
            5 => Some(Self::Rem),
            6 => Some(Self::Neg),
            7 => Some(Self::Not),
            8 => Some(Self::BitNot),
            9 => Some(Self::BitAnd),
            10 => Some(Self::BitOr),
            11 => Some(Self::BitXor),
            12 => Some(Self::Shl),
            13 => Some(Self::Shr),
            14 => Some(Self::Eq),
            15 => Some(Self::Ord),
            16 => Some(Self::Sized),
            17 => Some(Self::Unsized),
            18 => Some(Self::Deref),
            19 => Some(Self::DerefMut),
            20 => Some(Self::Index),
            21 => Some(Self::IndexMut),
            22 => Some(Self::Slice),
            23 => Some(Self::SliceMut),
            24 => Some(Self::Iterable),
            25 => Some(Self::Iterator),
            26 => Some(Self::Simd),
            27 => Some(Self::SimdMask),
            28 => Some(Self::IntoError),
            _ => None,
        }
    }

    /// Canonical name of the operator output associated type.
    pub const OUTPUT_ASSOC_TYPE: &'static str = "Output";
    /// Canonical name of the dereference target associated type.
    pub const TARGET_ASSOC_TYPE: &'static str = "Target";
    /// Canonical name of the iterator item associated type.
    pub const ITEM_ASSOC_TYPE: &'static str = "Item";
    /// Canonical name of the iterable iterator associated type.
    pub const ITER_ASSOC_TYPE: &'static str = "Iter";
    /// Canonical name of the SIMD lane associated type.
    pub const LANE_ASSOC_TYPE: &'static str = "Lane";
    /// Canonical name of the SIMD mask bits associated type.
    pub const BITS_ASSOC_TYPE: &'static str = "Bits";
    /// Canonical name of the SIMD lane-count associated const.
    pub const LANES_ASSOC_CONST: &'static str = "Lanes";

    const ADD_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Add];
    const SUB_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Sub];
    const MUL_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Mul];
    const DIV_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Div];
    const REM_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Rem];
    const NEG_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Neg];
    const NOT_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Not];
    const BIT_NOT_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::BitNot];
    const BIT_AND_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::BitAnd];
    const BIT_OR_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::BitOr];
    const BIT_XOR_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::BitXor];
    const SHL_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Shl];
    const SHR_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Shr];
    const EQ_METHODS: [BuiltinTraitMethod; 2] = [BuiltinTraitMethod::Eq, BuiltinTraitMethod::Ne];
    const ORD_METHODS: [BuiltinTraitMethod; 4] = [
        BuiltinTraitMethod::Lt,
        BuiltinTraitMethod::Le,
        BuiltinTraitMethod::Gt,
        BuiltinTraitMethod::Ge,
    ];
    const NO_METHODS: [BuiltinTraitMethod; 0] = [];
    const DEREF_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Deref];
    const DEREF_MUT_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::DerefMut];
    const INDEX_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Index];
    const INDEX_MUT_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::IndexMut];
    const SLICE_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::Slice];
    const SLICE_MUT_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::SliceMut];
    const ITERABLE_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::IterableIter];
    const ITERATOR_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::IteratorNext];
    const INTO_ERROR_METHODS: [BuiltinTraitMethod; 1] = [BuiltinTraitMethod::IntoError];
    const OUTPUT_ASSOC_TYPES: [BuiltinAssociatedType; 1] = [BuiltinAssociatedType::Output];
    const TARGET_ASSOC_TYPES: [BuiltinAssociatedType; 1] = [BuiltinAssociatedType::Target];
    const ITEM_ASSOC_TYPES: [BuiltinAssociatedType; 1] = [BuiltinAssociatedType::Item];
    const LANE_ASSOC_TYPES: [BuiltinAssociatedType; 1] = [BuiltinAssociatedType::Lane];
    const BITS_ASSOC_TYPES: [BuiltinAssociatedType; 1] = [BuiltinAssociatedType::Bits];
    const ITERABLE_ASSOC_TYPES: [BuiltinAssociatedType; 2] =
        [BuiltinAssociatedType::Item, BuiltinAssociatedType::Iter];
    const NO_ASSOC_TYPES: [BuiltinAssociatedType; 0] = [];
    const LANES_ASSOC_CONSTS: [BuiltinAssociatedConst; 1] = [BuiltinAssociatedConst::Lanes];
    const NO_ASSOC_CONSTS: [BuiltinAssociatedConst; 0] = [];
    const DEREF_SUPERTRAITS: [BuiltinSupertrait; 1] = [BuiltinSupertrait {
        trait_id: Self::Deref,
        preserves_trait_args: false,
    }];
    const INDEX_SUPERTRAITS: [BuiltinSupertrait; 1] = [BuiltinSupertrait {
        trait_id: Self::Index,
        preserves_trait_args: true,
    }];
    const SLICE_SUPERTRAITS: [BuiltinSupertrait; 1] = [BuiltinSupertrait {
        trait_id: Self::Slice,
        preserves_trait_args: true,
    }];
    const SIMD_MASK_SUPERTRAITS: [BuiltinSupertrait; 1] = [BuiltinSupertrait {
        trait_id: Self::Simd,
        preserves_trait_args: false,
    }];
    const NO_SUPERTRAITS: [BuiltinSupertrait; 0] = [];

    /// All builtin traits in canonical registry order.
    pub const ALL: [Self; 28] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Rem,
        Self::Neg,
        Self::Not,
        Self::BitNot,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::Shl,
        Self::Shr,
        Self::Eq,
        Self::Ord,
        Self::Sized,
        Self::Unsized,
        Self::Deref,
        Self::DerefMut,
        Self::Index,
        Self::IndexMut,
        Self::Slice,
        Self::SliceMut,
        Self::Iterable,
        Self::Iterator,
        Self::Simd,
        Self::SimdMask,
        Self::IntoError,
    ];

    const DESCRIPTORS: &'static [(Self, BuiltinTraitDescriptor)] = &[
        Self::descriptor_entry(
            Self::Add,
            "Add",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::ADD_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Sub,
            "Sub",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::SUB_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Mul,
            "Mul",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::MUL_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Div,
            "Div",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::DIV_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Rem,
            "Rem",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::REM_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Neg,
            "Neg",
            0,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::NEG_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Not,
            "Not",
            0,
            &Self::NO_ASSOC_TYPES,
            &Self::NOT_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::BitNot,
            "BitNot",
            0,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::BIT_NOT_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::BitAnd,
            "BitAnd",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::BIT_AND_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::BitOr,
            "BitOr",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::BIT_OR_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::BitXor,
            "BitXor",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::BIT_XOR_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Shl,
            "Shl",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::SHL_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Shr,
            "Shr",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::SHR_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Eq,
            "Eq",
            1,
            &Self::NO_ASSOC_TYPES,
            &Self::EQ_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Ord,
            "Ord",
            1,
            &Self::NO_ASSOC_TYPES,
            &Self::ORD_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Sized,
            "Sized",
            0,
            &Self::NO_ASSOC_TYPES,
            &Self::NO_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Unsized,
            "Unsized",
            0,
            &Self::NO_ASSOC_TYPES,
            &Self::NO_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Deref,
            "Deref",
            0,
            &Self::TARGET_ASSOC_TYPES,
            &Self::DEREF_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::DerefMut,
            "DerefMut",
            0,
            &Self::TARGET_ASSOC_TYPES,
            &Self::DEREF_MUT_METHODS,
            &Self::DEREF_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Index,
            "Index",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::INDEX_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::IndexMut,
            "IndexMut",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::INDEX_MUT_METHODS,
            &Self::INDEX_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Slice,
            "Slice",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::SLICE_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::SliceMut,
            "SliceMut",
            1,
            &Self::OUTPUT_ASSOC_TYPES,
            &Self::SLICE_MUT_METHODS,
            &Self::SLICE_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Iterable,
            "Iterable",
            0,
            &Self::ITERABLE_ASSOC_TYPES,
            &Self::ITERABLE_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Iterator,
            "Iterator",
            0,
            &Self::ITEM_ASSOC_TYPES,
            &Self::ITERATOR_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::Simd,
            "Simd",
            0,
            &Self::LANE_ASSOC_TYPES,
            &Self::NO_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::SimdMask,
            "SimdMask",
            0,
            &Self::BITS_ASSOC_TYPES,
            &Self::NO_METHODS,
            &Self::SIMD_MASK_SUPERTRAITS,
        ),
        Self::descriptor_entry(
            Self::IntoError,
            "IntoError",
            1,
            &Self::NO_ASSOC_TYPES,
            &Self::INTO_ERROR_METHODS,
            &Self::NO_SUPERTRAITS,
        ),
    ];

    const fn descriptor_entry(
        trait_id: Self,
        name: &'static str,
        generic_count: usize,
        associated_types: &'static [BuiltinAssociatedType],
        required_methods: &'static [BuiltinTraitMethod],
        supertraits: &'static [BuiltinSupertrait],
    ) -> (Self, BuiltinTraitDescriptor) {
        (
            trait_id,
            BuiltinTraitDescriptor {
                name,
                generic_count,
                associated_types,
                required_methods,
                supertraits,
            },
        )
    }

    /// Returns the complete descriptor for this builtin trait.
    pub fn descriptor(self) -> BuiltinTraitDescriptor {
        let index = match self {
            Self::Add => 0,
            Self::Sub => 1,
            Self::Mul => 2,
            Self::Div => 3,
            Self::Rem => 4,
            Self::Neg => 5,
            Self::Not => 6,
            Self::BitNot => 7,
            Self::BitAnd => 8,
            Self::BitOr => 9,
            Self::BitXor => 10,
            Self::Shl => 11,
            Self::Shr => 12,
            Self::Eq => 13,
            Self::Ord => 14,
            Self::Sized => 15,
            Self::Unsized => 16,
            Self::Deref => 17,
            Self::DerefMut => 18,
            Self::Index => 19,
            Self::IndexMut => 20,
            Self::Slice => 21,
            Self::SliceMut => 22,
            Self::Iterable => 23,
            Self::Iterator => 24,
            Self::Simd => 25,
            Self::SimdMask => 26,
            Self::IntoError => 27,
        };
        Self::DESCRIPTORS[index].1
    }

    /// Parses a canonical builtin trait name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::DESCRIPTORS
            .iter()
            .find_map(|(trait_id, descriptor)| (descriptor.name == name).then_some(*trait_id))
    }

    /// Returns the canonical trait name.
    pub fn name(self) -> &'static str {
        self.descriptor().name
    }

    /// Returns the number of generic type parameters.
    pub fn generic_count(self) -> usize {
        self.descriptor().generic_count
    }

    /// Reports whether this trait declares the named associated type.
    pub fn has_associated_type(self, name: &str) -> bool {
        self.associated_types()
            .iter()
            .any(|associated_type| associated_type.name() == name)
    }

    /// Returns this trait's associated types in declaration order.
    pub fn associated_types(self) -> &'static [BuiltinAssociatedType] {
        self.descriptor().associated_types
    }

    /// Reports whether this trait declares the named associated const.
    pub fn has_associated_const(self, name: &str) -> bool {
        self.associated_consts()
            .iter()
            .any(|associated_const| associated_const.name() == name)
    }

    /// Returns this trait's associated consts in declaration order.
    pub fn associated_consts(self) -> &'static [BuiltinAssociatedConst] {
        match self {
            Self::Simd => &Self::LANES_ASSOC_CONSTS,
            _ => &Self::NO_ASSOC_CONSTS,
        }
    }

    /// Returns required methods in declaration order.
    pub fn required_methods(self) -> &'static [BuiltinTraitMethod] {
        self.descriptor().required_methods
    }

    /// Returns supertrait edges in declaration order.
    pub fn supertraits(self) -> &'static [BuiltinSupertrait] {
        self.descriptor().supertraits
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Complete semantic schema for one builtin trait.
pub struct BuiltinTraitDescriptor {
    /// Canonical trait name.
    pub name: &'static str,
    /// Number of generic type parameters.
    pub generic_count: usize,
    /// Associated types declared by the trait.
    pub associated_types: &'static [BuiltinAssociatedType],
    /// Required methods in declaration order.
    pub required_methods: &'static [BuiltinTraitMethod],
    /// Supertrait edges in declaration order.
    pub supertraits: &'static [BuiltinSupertrait],
}

#[cfg(test)]
mod const_expr_id_tests {
    use super::*;
    use nia_source::{SourceId, SourceRevision, SourceVersion};
    use nia_span::Span;

    #[test]
    fn syntax_identity_tracks_revision_without_changing_site_label() {
        let source = SourceId::isolated();
        let first = VersionedNodeKey::span(
            SourceVersion {
                id: source,
                revision: SourceRevision::INITIAL,
            },
            SyntaxKind::Expr,
            Span::new(12, 17),
        );
        let updated = VersionedNodeKey::span(
            SourceVersion {
                id: source,
                revision: SourceRevision(1),
            },
            SyntaxKind::Expr,
            Span::new(12, 17),
        );
        let first_id = ConstExprId::from_syntax(first);
        let updated_id = ConstExprId::from_syntax(updated);

        assert_ne!(first_id, updated_id);
        assert_eq!(first_id.stable_label(), updated_id.stable_label());
        assert_ne!(
            first_id.stable_label(),
            ConstExprId::synthetic(0).stable_label()
        );
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
