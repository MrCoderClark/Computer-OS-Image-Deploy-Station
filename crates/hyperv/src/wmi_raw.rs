//! Raw COM helpers for the one Hyper-V operation wmi-rs doesn't express:
//! building a CIM-XML instance text for DefineSystem's string parameters.
//!
//! DefineSystem takes `SystemSettings: string` and `ResourceSettings:
//! string[]` where each string is the CIM-XML representation of a
//! Msvm_VirtualSystemSettingData / Msvm_MemorySettingData / etc. instance.
//! Only way to produce that text from COM is:
//!   IWbemServices.GetObject -> IWbemClassObject.SpawnInstance -> Put(fields)
//!   -> GetObjectText(0) -> BSTR
//!
//! wmi-rs's own method machinery does the GetObject+SpawnInstance+Put dance
//! for a METHOD's inputs, but doesn't expose GetObjectText. We reach past it
//! into the `pub svc` on WMIConnection and build the instance ourselves.

use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{IWbemClassObject, IWbemContext, WBEM_GENERIC_FLAG_TYPE};
use windows::core::{BSTR, PCWSTR};

use wmi::{Variant, WMIConnection};

use crate::types::{Error, Result};

/// Fetch the class definition for a WMI class. Needed before SpawnInstance.
fn get_class(wmi: &WMIConnection, class_name: &str) -> Result<IWbemClassObject> {
    let name = BSTR::from(class_name);
    let mut class_obj: Option<IWbemClassObject> = None;
    unsafe {
        wmi.svc
            .GetObject(
                &name,
                WBEM_GENERIC_FLAG_TYPE(0),
                // No context. windows 0.60 has `impl<T> Param<T> for Option<&T>`
                // so this coerces to a null IWbemContext at the ABI layer,
                // which Hyper-V's class lookups handle fine.
                None::<&IWbemContext>,
                Some(&mut class_obj),
                None,
            )
            .map_err(|e| Error::Com(format!("GetObject({class_name}): {e}")))?;
    }
    class_obj.ok_or_else(|| Error::Com(format!("GetObject({class_name}) returned no object")))
}

/// Create a fresh, blank instance of a WMI class. Call put_* to populate
/// fields, then instance_to_mof/build_cim_xml_instance to serialize.
/// Currently unused -- all VSSD construction goes through the direct
/// hand-rolled XML path -- kept for diagnostic / future resource-setting work.
#[allow(dead_code)]
pub(crate) fn spawn_instance(wmi: &WMIConnection, class_name: &str) -> Result<IWbemClassObject> {
    let class_obj = get_class(wmi, class_name)?;
    unsafe {
        class_obj
            .SpawnInstance(0)
            .map_err(|e| Error::Com(format!("SpawnInstance({class_name}): {e}")))
    }
}

/// Set a string property on an instance.
#[allow(dead_code)]
pub(crate) fn put_string(obj: &IWbemClassObject, name: &str, value: &str) -> Result<()> {
    put_variant(obj, name, Variant::String(value.to_string()))
}

/// Set a uint64 property. CIM/Hyper-V resource quantities (memory MB, CPU
/// count, etc.) are all uint64 in MOF.
#[allow(dead_code)]
pub(crate) fn put_u64(obj: &IWbemClassObject, name: &str, value: u64) -> Result<()> {
    put_variant(obj, name, Variant::UI8(value))
}

/// Internal: push a Variant through the COM VARIANT dance.
fn put_variant(obj: &IWbemClassObject, name: &str, variant: Variant) -> Result<()> {
    // Put on IWbemClassObject needs a UTF-16 null-terminated name and a
    // &VARIANT. BSTR is both null-terminated and length-prefixed, so we
    // can get a PCWSTR off its raw pointer.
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

/// Serialize an instance to MOF text. **Not what DefineSystem wants.** Keeping
/// this exposed for debug/log use only. See `build_cim_xml_instance` below
/// for the format Hyper-V actually accepts.
#[allow(dead_code)]
pub(crate) fn instance_to_mof(obj: &IWbemClassObject) -> Result<String> {
    unsafe {
        let bstr = obj
            .GetObjectText(0)
            .map_err(|e| Error::Com(format!("GetObjectText: {e}")))?;
        Ok(bstr.to_string())
    }
}

/// Build a CIM-XML representation of a WMI instance from a class name and
/// (field, string value) pairs.
///
/// Hyper-V's DefineSystem / AddResourceSettings methods declare their
/// "embedded instance" string parameters as CIM-XML (DMTF DSP0201), not MOF.
/// IWbemClassObject.GetObjectText only produces MOF, and the .NET flavor-aware
/// path (ManagementObject.GetText(CimDtd20)) lives in SWbemObjectEx -- not
/// cleanly reachable from windows-rs. The schema is small enough that
/// hand-building the XML is cheaper than wiring up the scripting proxy.
///
/// Format (compact, one-line per field, from DSP0201 section 9):
/// ```text
/// <INSTANCE CLASSNAME="ClassName">
///   <PROPERTY NAME="Field" TYPE="string">
///     <VALUE>value</VALUE>
///   </PROPERTY>
///   ...
/// </INSTANCE>
/// ```
///
/// All values are passed as `string` TYPE; Hyper-V coerces when the MOF
/// declares a numeric type. Values are XML-escaped.
pub(crate) fn build_cim_xml_instance(class: &str, fields: &[(&str, &str)]) -> String {
    let mut xml = String::with_capacity(256);
    xml.push_str(r#"<INSTANCE CLASSNAME=""#);
    xml.push_str(&xml_escape(class));
    xml.push_str("\">");
    for (name, value) in fields {
        xml.push_str(r#"<PROPERTY NAME=""#);
        xml.push_str(&xml_escape(name));
        xml.push_str(r#"" TYPE="string"><VALUE>"#);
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
