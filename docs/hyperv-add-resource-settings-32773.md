# Hyper-V `AddResourceSettings` failing with 32773 — root cause and fix

## Symptom

```
cargo run -p imaging-hyperv --example create_attach_delete
```

VM creation and VHDX creation succeeded, but attaching the VHDX failed on the
first `Msvm_VirtualSystemManagementService.AddResourceSettings` call (adding a
SCSI controller):

```
add_resource_settings job ... failed: code=32773 state=10
msg='ds-smoketest-449ae662' failed to add resources. (Virtual machine ID ...)
```

`GetErrorEx` and the `Microsoft-Windows-Hyper-V-VMMS-Admin` event log (event
15080) only repeated the generic "failed to add resources" message. Every
variation of the resource XML we tried (hand-built CIM-XML, cloned template,
class defaults, MOF) failed the same way. Meanwhile `Add-VMScsiController` on
the exact same VM worked, so the VM itself was fine.

## Root cause

The CIM-XML strings never reached Hyper-V intact. The bug was in how
`BstrArrayVariant::new` (`crates/hyperv/src/wmi_raw.rs`) filled the
`SAFEARRAY` used for the `ResourceSettings: string[]` parameter:

```rust
// BEFORE (wrong)
SafeArrayPutElement(sa, &idx, &bstr as *const BSTR as *const c_void)
```

For `VT_BSTR` (and `VT_UNKNOWN` / `VT_DISPATCH`), `SafeArrayPutElement`
expects `pv` to be **the BSTR itself** (the string pointer), not a pointer to
a BSTR. From the Win32 docs: *"The variant types VT_DISPATCH, VT_UNKNOWN, and
VT_BSTR are pointers, and do not require another level of indirection."*

Passing `&bstr` made the runtime treat the address of the Rust `BSTR` value
(a stack slot holding a pointer) as if it were string data. It read a length
prefix from the 4 bytes before that stack slot and copied garbage into the
array. Hyper-V got an unparseable embedded instance and failed the job with
the generic 32773 error.

Why only this call failed: `AddResourceSettings` is the only method we call
with a `string[]` input built through `BstrArrayVariant`. `DefineSystem` and
`CreateVirtualHardDisk` take their embedded instances as scalar strings, which
go through wmi-rs's own (correct) marshalling.

This bug very likely also caused the `STATUS_HEAP_CORRUPTION` crash seen
earlier when `BstrArrayVariant` called `SafeArrayDestroy` in `Drop`.
Destroying an array whose BSTR elements were built from garbage frees bogus
allocations. It was not a sign that `IWbemClassObject::Put` makes a shallow
copy.

## Fixes

### 1. Correct SAFEARRAY marshalling (the actual fix)

`crates/hyperv/src/wmi_raw.rs`:

```rust
// AFTER
SafeArrayPutElement(sa, &idx, bstr.as_ptr() as *const c_void)
```

### 2. Build resource settings the way Hyper-V's own tools do

`crates/hyperv/src/vhd_attach.rs` was rewritten. It no longer hand-builds the
SCSI controller / disk drive / VHD XML or tries MOF and clone experiments.
Each layer now:

1. Gets the host's **default settings object** for its `ResourceSubType`:
   `Msvm_AllocationCapabilities` (matched by `ResourceSubType`) →
   `REFERENCES OF {...} WHERE ResultClass = Msvm_SettingsDefineCapabilities` →
   the entry with `ValueRole = 0` (Default) → `GetObject(PartComponent)`.
2. Sets only the fields that differ (`Parent`, `AddressOnParent`,
   `HostResource`) with `Put` on that local copy.
3. Serializes it with WMI's native CIM-XML encoder, `IWbemObjectTextSrc::GetText(WMI_OBJ_TEXT_CIM_DTD_2_0)`.
   This is the same encoder behind .NET's `GetText(TextFormat.CimDtd20)`.
4. Passes the text to `AddResourceSettings` and uses the returned REF as the
   next layer's `Parent`.

| Layer           | ResourceSubType                               | Class                                |
|-----------------|-----------------------------------------------|--------------------------------------|
| SCSI controller | `Microsoft:Hyper-V:Synthetic SCSI Controller` | `Msvm_ResourceAllocationSettingData` |
| Disk drive      | `Microsoft:Hyper-V:Synthetic Disk Drive`      | `Msvm_ResourceAllocationSettingData` |
| VHD             | `Microsoft:Hyper-V:Virtual Hard Disk`         | `Msvm_StorageAllocationSettingData`  |

This removes the guesswork about which properties and CIM types Hyper-V
wants. It also follows host defaults across Hyper-V versions.

`find_scsi_controller` now matches RASDs whose `InstanceID` *starts with*
`Microsoft:<VM-GUID>\` instead of merely containing the GUID.

### 3. New helpers in `wmi_raw.rs`

- `get_object(wmi, path)`: `IWbemServices::GetObject` wrapper.
- `object_to_cim_xml(obj)`: native CIM-XML (DSP0201) serialization through
  `IWbemObjectTextSrc`. The old comment claiming this "isn't cleanly reachable
  from windows-rs" was wrong: it is in `windows::Win32::System::Wmi`.
- `put_string_array(obj, name, values)`: sets a `string[]` property (used for
  `HostResource`).

## Verification

Run from an elevated shell (Hyper-V WMI returns no `Msvm_*` rows to
non-elevated processes):

```
cargo run -p imaging-hyperv --example create_attach_delete
...
attach_vhdx: added disk drive ...\0\0\D
attach_vhdx: attached VHDX ...\0\0\L
  Attach OK
  VM deleted
  VHDX file deleted

create+attach+delete round-trip OK.
```

## Follow-ups

- `BstrArrayVariant`'s `Drop` is intentionally empty (it leaks one small
  SAFEARRAY per call). Now that the elements are valid BSTRs, calling
  `SafeArrayDestroy` after `Put` should be safe, because `Put` copies the
  value. Re-enable it and re-test.
- `build_cim_xml_instance_with_array` is now unused (compiler warning). Other
  diagnostic helpers (`full_instance_to_cim_xml`, `build_rasd_from_class_defaults`,
  `get_default_rasd_text`, `spawn_instance`, `instance_to_mof`) can be removed
  or switched to `object_to_cim_xml`.
- `vm_create.rs` / `vhd.rs` still hand-build CIM-XML. They work, but could
  move to the default-template + `object_to_cim_xml` approach for consistency.
- `tools/diagnose-scsi-rasd.ps1` and `rasd-dump.txt` were debugging aids for
  this issue and can be deleted.
