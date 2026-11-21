// The compiled manifest as JSON: a mirror of `crates/zn-engine/src/manifest.rs`, which is the contract.
// Keys are listed in the Rust field order; optional keys are omitted when they hold the default, exactly as
// the Rust serializer writes them, so a manifest round-trips through the engine unchanged.

import type { FilterJson } from "./filter.ts";

export const MANIFEST_FORMAT = 1;

export type Json = null | boolean | number | string | readonly Json[] | { readonly [key: string]: Json };

export interface ManifestJson {
  readonly format: number;
  readonly module: ModuleInfoJson;
  readonly models?: readonly ModelJson[];
  readonly extensions?: readonly ModelExtensionJson[];
  readonly roles?: readonly RoleJson[];
  readonly access?: readonly ModelAccessJson[];
  readonly rules?: readonly RecordRuleJson[];
}

export interface ModuleInfoJson {
  readonly name: string;
  readonly version: string;
  readonly framework: string;
  readonly label: string;
  readonly summary: string;
  readonly depends?: readonly string[];
  readonly bridge?: true;
}

export interface ModelJson {
  readonly id: string;
  readonly stable_id: number;
  readonly label: string;
  readonly help: string;
  readonly fields: readonly FieldJson[];
  readonly order?: readonly OrderTermJson[];
  readonly display?: string;
  readonly capabilities?: CapabilitiesJson;
  readonly constraints?: readonly ConstraintJson[];
}

export interface ModelExtensionJson {
  readonly target: string;
  readonly fields: readonly FieldJson[];
}

export interface FieldJson {
  readonly name: string;
  readonly stable_id: number;
  readonly label: string;
  readonly help: string;
  readonly type: FieldTypeJson;
  readonly required?: true;
  readonly readonly?: true;
  readonly index?: true;
  readonly pii?: boolean;
  readonly secret?: true;
  readonly default?: Json;
  readonly compute?: ComputeJson;
}

export type OnDelete = "restrict" | "cascade" | "set_null";

export type FieldTypeJson =
  | { readonly kind: "string"; readonly max?: number }
  | { readonly kind: "text" | "rich_text" | "email" | "phone" | "url" }
  | { readonly kind: "bool" | "int" | "date" | "datetime" | "json" }
  | { readonly kind: "decimal"; readonly precision: number; readonly scale: number }
  | { readonly kind: "money"; readonly currency: string }
  | { readonly kind: "enum"; readonly values: readonly EnumValueJson[] }
  | { readonly kind: "ref"; readonly target: string; readonly on_delete?: "cascade" | "set_null" }
  | { readonly kind: "ref_many"; readonly target: string }
  | { readonly kind: "children"; readonly target: string; readonly inverse: string }
  | { readonly kind: "file"; readonly max_bytes?: number; readonly mime?: readonly string[] };

export type FieldKindName = FieldTypeJson["kind"];

/** Every field kind the manifest knows, in the Rust declaration order. */
export const FIELD_KINDS: readonly FieldKindName[] = [
  "string",
  "text",
  "rich_text",
  "email",
  "phone",
  "url",
  "bool",
  "int",
  "decimal",
  "money",
  "date",
  "datetime",
  "enum",
  "ref",
  "ref_many",
  "children",
  "json",
  "file",
];

export interface EnumValueJson {
  readonly key: string;
  readonly label: string;
}

export interface ComputeJson {
  readonly function: string;
  readonly depends: readonly string[];
  readonly store?: true;
}

export interface OrderTermJson {
  readonly field: string;
  readonly desc?: true;
}

export interface CapabilitiesJson {
  readonly history?: true;
  readonly timeline?: true;
  readonly search?: readonly string[];
  readonly embed?: readonly string[];
  readonly files?: true;
  readonly analytics?: true;
  readonly immutable_when?: FilterJson;
}

export type ConstraintJson =
  | { readonly kind: "unique"; readonly name: string; readonly fields: readonly string[]; readonly message: string }
  | { readonly kind: "check"; readonly name: string; readonly filter: FilterJson; readonly message: string };

export interface RoleJson {
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly implies?: readonly string[];
}

export interface ModelAccessJson {
  readonly model: string;
  readonly role: string;
  readonly read?: true;
  readonly create?: true;
  readonly update?: true;
  readonly delete?: true;
}

export interface RecordRuleJson {
  readonly name: string;
  readonly model: string;
  readonly roles?: readonly string[];
  readonly filter: FilterJson;
  readonly ops: RuleOpsJson;
}

export interface RuleOpsJson {
  readonly read?: true;
  readonly create?: true;
  readonly update?: true;
  readonly delete?: true;
}
