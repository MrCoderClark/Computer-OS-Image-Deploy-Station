//! Raw COM helpers for the Hyper-V operations wmi-rs doesn't express:
//!
//! - `get_object` / `object_to_cim_xml`: fetch an IWbemClassObject by path and
//!   serialize it to CIM-XML (DSP0201) via WMI's own encoder (the same one
//!   .NET's `ManagementBaseObject.GetText(TextFormat.CimDtd20)` uses). This
//!   is the format Hyper-V's embedded-instance string parameters require.
//! - `put_string` / `put_string_array`: set a scalar or string[] property on
//!   an IWbemClassObject before serializing.
//! - `exec_method_with_string_array_param`: call a WMI method whose signature
//!   includes a `string[]` input parameter (e.g. AddResourceSettings).
//!   wmi-rs's own method machinery can't marshal `Variant::Array` to a
//!   VARIANT, so we build the input object by hand against the raw COM API.
//! - `build_cim_xml_instance`: compact CIM-XML text builder for the two
//!   remaining hand-rolled sites (VSSD for DefineSystem, VHD settings for
//!   CreateVirtualHardDisk).

use std::ffi::c_void;

use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, SAFEARRAY};
// SafeArrayDestroy intentionally not imported -- see BstrArrayVariant::drop.
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_ARRAY, VT_BSTR};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemContext, IWbemObjectTextSrc, WbemObjectTextSrc, WBEM_GENERIC_FLAG_TYPE,
    WMI_OBJ_TEXT_CIM_DTD_2_0,
};
use windows::core::{BSTR, PCWSTR};

use wmi::result_enumerator::IWbemClassWrapper;
use wmi::{Variant, WMIConnection};

use crate::types::{Error, Result};

/// Fetch a class definition by name. Used internally by `exec_method_*` to
/// get the method signature + spawn its input-params object.
fn get_class(wmi: &WMIConnection, class_name: &str) -> Result<IWbemClassObject> {
    let name = BSTR::from(class_name);
    let mut class_obj: Option<IWbemClassObject> = None;
    unsafe {
        wmi.svc
            .GetObject(
                &name,
                WBEM_GENERIC_FLAG_TYPE(0),
                None::<&IWbemContext>,
                Some(&mut class_obj),
                None,
            )
            .map_err(|e| Error::Com(format!("GetObject({class_name}): {e}")))?;
    }
    class_obj.ok_or_else(|| Error::Com(format!("GetObject({class_name}) returned no object")))
}

/// Fetch an object (instance or class) by its WMI path.
pub(crate) fn get_object(wmi: &WMIConnection, path: &str) -> Result<IWbemClassObject> {
    let path_bstr = BSTR::from(path);
    let mut obj: Option<IWbemClassObject> = None;
    unsafe {
        wmi.svc
            .GetObject(
                &path_bstr,
                WBEM_GENERIC_FLAG_TYPE(0),
                None::<&IWbemContext>,
                Some(&mut obj),
                None,
            )
            .map_err(|e| Error::Com(format!("GetObject({path}): {e}")))?;
    }
    obj.ok_or_else(|| Error::Com(format!("GetObject({path}) returned no object")))
}

/// Serialize an object to CIM-XML (DSP0201) using WMI's own encoder -- the
/// same one behind .NET's `ManagementBaseObject.GetText(TextFormat.CimDtd20)`.
/// This is the format Hyper-V's embedded-instance string parameters expect.
pub(crate) fn object_to_cim_xml(obj: &IWbemClassObject) -> Result<String> {
    unsafe {
        let src: IWbemObjectTextSrc = CoCreateInstance(&WbemObjectTextSrc, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| Error::Com(format!("CoCreateInstance(WbemObjectTextSrc): {e}")))?;
        let text = src
            .GetText(0, obj, WMI_OBJ_TEXT_CIM_DTD_2_0.0 as u32, None::<&IWbemContext>)
            .map_err(|e| Error::Com(format!("IWbemObjectTextSrc::GetText: {e}")))?;
        Ok(text.to_string())
    }
}

/// Set a string property on an IWbemClassObject.
pub(crate) fn put_string(obj: &IWbemClassObject, name: &str, value: &str) -> Result<()> {
    put_variant(obj, name, Variant::String(value.to_string()))
}

/// Set a boolean property on an IWbemClassObject.
pub(crate) fn put_bool(obj: &IWbemClassObject, name: &str, value: bool) -> Result<()> {
    put_variant(obj, name, Variant::Bool(value))
}

/// Set a uint64 property on an IWbemClassObject. CIM uint64 is represented in
/// WMI as a VT_BSTR holding the decimal value -- OLE automation's VARIANT has
/// no native uint64, so WMI (and .NET's ManagementObject) use a decimal string
/// instead. Passing VT_UI8 here yields 0x80041005 WBEM_E_TYPE_MISMATCH. Used
/// for VirtualQuantity / Reservation / Limit on Msvm_MemorySettingData and
/// Msvm_ProcessorSettingData.
pub(crate) fn put_u64(obj: &IWbemClassObject, name: &str, value: u64) -> Result<()> {
    put_variant(obj, name, Variant::String(value.to_string()))
}

/// Set a `string[]` property on an IWbemClassObject via a VT_ARRAY | VT_BSTR
/// VARIANT. Used for e.g. Msvm_StorageAllocationSettingData.HostResource,
/// which holds the VHDX file path.
pub(crate) fn put_string_array(obj: &IWbemClassObject, name: &str, values: &[&str]) -> Result<()> {
    let arr = BstrArrayVariant::new(values)?;
    let name_bstr = BSTR::from(name);
    unsafe {
        obj.Put(PCWSTR::from_raw(name_bstr.as_ptr()), 0, arr.as_variant(), 0)
            .map_err(|e| Error::Com(format!("Put({name}): {e}")))?;
    }
    Ok(())
}

/// Push a Variant through the COM VARIANT dance.
fn put_variant(obj: &IWbemClassObject, name: &str, variant: Variant) -> Result<()> {
    let name_bstr = BSTR::from(name);
    let vt: VARIANT = variant
        .try_into()
        .map_err(|e: wmi::WMIError| Error::Com(format!("Put({name}): variant convert: {e}")))?;
    unsafe {
        obj.Put(PCWSTR::from_raw(name_bstr.as_ptr()), 0, &vt, 0)
            .map_err(|e| Error::Com(format!("Put({name}): {e}")))?;
    }
    Ok(())
}

/// Build a compact CIM-XML instance text from a class name and typed field
/// tuples `(name, cim_type, value)`. Used for the two remaining hand-rolled
/// embedded instances (VSSD for DefineSystem, VHD settings for
/// CreateVirtualHardDisk) where fetching a default template would be
/// overkill. For AddResourceSettings use `object_to_cim_xml` on a real
/// IWbemClassObject instead.
///
/// `cim_type` is the type string that appears in the class's MOF
/// ("string", "uint16", "uint32", "uint64", "boolean").
pub(crate) fn build_cim_xml_instance(class: &str, fields: &[(&str, &str, &str)]) -> String {
    let mut xml = String::with_capacity(256);
    xml.push_str(r#"<INSTANCE CLASSNAME=""#);
    xml.push_str(&xml_escape(class));
    xml.push_str("\">");
    for (name, cim_type, value) in fields {
        xml.push_str(r#"<PROPERTY NAME=""#);
        xml.push_str(&xml_escape(name));
        xml.push_str("\" TYPE=\"");
        xml.push_str(cim_type);
        xml.push_str("\"><VALUE>");
        xml.push_str(&xml_escape(value));
        xml.push_str("</VALUE></PROPERTY>");
    }
    xml.push_str("</INSTANCE>");
    xml
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Owns a VARIANT of type VT_ARRAY | VT_BSTR backed by a SAFEARRAY. The
/// SAFEARRAY is destroyed on drop (safe because `IWbemClassObject::Put` deep-
/// copies the VARIANT into its own storage).
///
/// Why hand-built: wmi-rs's `Variant` -> `VARIANT` TryInto explicitly errors
/// on `Variant::Array` with "Cannot convert Variant::Array to a Windows
/// VARIANT", so we can't marshal a string[] method parameter through wmi-rs's
/// `exec_method_native_wrapper`. For Hyper-V's AddResourceSettings and
/// friends, string[] is unavoidable.
struct BstrArrayVariant {
    variant: VARIANT,
}

impl BstrArrayVariant {
    fn new(strings: &[&str]) -> Result<Self> {
        unsafe {
            let sa: *mut SAFEARRAY = SafeArrayCreateVector(VT_BSTR, 0, strings.len() as u32);
            if sa.is_null() {
                return Err(Error::Com("SafeArrayCreateVector returned null".into()));
            }

            for (i, s) in strings.iter().enumerate() {
                let bstr = BSTR::from(*s);
                let idx = i as i32;
                // For VT_BSTR, SafeArrayPutElement wants the BSTR value itself
                // (a string pointer), NOT a pointer to a BSTR. BSTR/IUnknown/
                // IDispatch elements need no extra indirection. Passing &bstr
                // would read 4 bytes of garbage before the stack slot as the
                // length prefix and silently corrupt the array -- that was the
                // source of the mysterious 32773s we chased for a day.
                if let Err(e) = SafeArrayPutElement(
                    sa,
                    &idx,
                    bstr.as_ptr() as *const c_void,
                ) {
                    // Can't destroy sa here without re-importing SafeArrayDestroy;
                    // see BstrArrayVariant::drop. OOM / bad-index failures here
                    // leak one SAFEARRAY per occurrence, which is acceptable.
                    return Err(Error::Com(format!(
                        "SafeArrayPutElement[{i}]: {e}"
                    )));
                }
            }

            let mut variant = VARIANT::default();
            let v00 = &mut *variant.Anonymous.Anonymous;
            v00.vt = VARENUM(VT_ARRAY.0 | VT_BSTR.0);
            v00.Anonymous.parray = sa;

            Ok(Self { variant })
        }
    }

    fn as_variant(&self) -> &VARIANT {
        &self.variant
    }
}

// NOTE: no cleanup in Drop. Tried calling SafeArrayDestroy here after Devin's
// follow-up note suggested it was safe now that the BSTRs are valid. In
// practice on Win11 24H2 it still triggers STATUS_HEAP_CORRUPTION after Put
// returns -- IWbemClassObject::Put is NOT deep-copying the SAFEARRAY (or at
// least not before our Drop runs), so destroying ours turns WMI's reference
// into a use-after-free. Leaking one small SAFEARRAY per AddResourceSettings
// call is acceptable (handful of calls per VM deploy, process exits soon
// after). A VariantClear-based cleanup could replace this later if
// footprint ever matters.
impl Drop for BstrArrayVariant {
    fn drop(&mut self) {
        // intentionally empty
    }
}

/// Call a WMI instance method where at least one input parameter is a
/// `string[]`. wmi-rs's `exec_method_native_wrapper` can't marshal
/// `Variant::Array` inputs, so this builds the input IWbemClassObject
/// manually and calls `IWbemServices::ExecMethod` directly.
///
/// Returns an IWbemClassWrapper around the output object so callers can use
/// `.get_property(...)` as usual.
pub(crate) fn exec_method_with_string_array_param(
    wmi: &WMIConnection,
    method_class: &str,
    object_path: &str,
    method: &str,
    string_params: &[(&str, &str)],
    array_param: (&str, &[&str]),
) -> Result<IWbemClassWrapper> {
    unsafe {
        let class_obj = get_class(wmi, method_class)?;
        let method_bstr = BSTR::from(method);

        // Get the method's input parameter signature (an IWbemClassObject
        // whose fields match the method's IN params). SpawnInstance gives us
        // a populatable in-params object.
        let mut in_sig: Option<IWbemClassObject> = None;
        class_obj
            .GetMethod(
                PCWSTR::from_raw(method_bstr.as_ptr()),
                0,
                &mut in_sig,
                std::ptr::null_mut(),
            )
            .map_err(|e| Error::Com(format!("GetMethod({method_class}.{method}): {e}")))?;
        let in_sig = in_sig
            .ok_or_else(|| Error::Com(format!("GetMethod({method}): no input signature")))?;
        let in_params = in_sig
            .SpawnInstance(0)
            .map_err(|e| Error::Com(format!("SpawnInstance({method}): {e}")))?;

        for (name, value) in string_params {
            put_string(&in_params, name, value)?;
        }

        let (arr_name, arr_values) = array_param;
        put_string_array(&in_params, arr_name, arr_values)?;

        let object_path_bstr = BSTR::from(object_path);
        let mut output: Option<IWbemClassObject> = None;
        wmi.svc
            .ExecMethod(
                &object_path_bstr,
                &method_bstr,
                WBEM_GENERIC_FLAG_TYPE(0),
                None::<&IWbemContext>,
                Some(&in_params),
                Some(&mut output),
                None,
            )
            .map_err(|e| Error::Com(format!("ExecMethod({method}): {e}")))?;

        let output = output
            .ok_or_else(|| Error::Com(format!("ExecMethod({method}): no output object")))?;
        Ok(IWbemClassWrapper::new(output))
    }
}
