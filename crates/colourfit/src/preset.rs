//! Baseline Lightroom develop preset (XMP `crs` namespace): neutral sliders, linear tone curve, no camera profile.
//! Sources: own design; XMP Camera Raw settings namespace (XMP spec part 2).

/// Fixed UUID so re-importing replaces rather than duplicates.
const UUID: &str = "6C0A1B7E2F4D4E0C9A3B5D7F1E2C4A60";

/// Settings beside the sliders the export check reads ([`crate::dataset::baseline_sliders`], all set to 0).
const SETTINGS: &[(&str, &str)] = &[
    ("WhiteBalance", "As Shot"),
    ("Sharpness", "0"),
    ("LuminanceSmoothing", "0"),
    ("ColorNoiseReduction", "0"),
    ("AutoLateralCA", "0"),
    ("ConvertToGrayscale", "False"),
    ("HasCrop", "False"),
];

pub fn baseline_xmp() -> String {
    let mut attrs = String::new();
    for (k, v) in SETTINGS {
        attrs.push_str(&format!("\n    crs:{k}=\"{v}\""));
    }
    for k in crate::dataset::baseline_sliders() {
        let zero = if k == "Exposure2012" { "0.00" } else { "0" };
        attrs.push_str(&format!("\n    crs:{k}=\"{zero}\""));
    }
    let curve = |name: &str| {
        format!("   <crs:{name}>\n    <rdf:Seq>\n     <rdf:li>0, 0</rdf:li>\n     <rdf:li>255, 255</rdf:li>\n    </rdf:Seq>\n   </crs:{name}>\n")
    };
    let curves: String = ["ToneCurvePV2012", "ToneCurvePV2012Red", "ToneCurvePV2012Green", "ToneCurvePV2012Blue"].iter().map(|n| curve(n)).collect();
    // every Point Color slot unused
    let points = "   <crs:PointColors>\n    <rdf:Seq>\n     <rdf:li>-1.000000, -1.000000, -1.000000, -1.000000, -1.000000, -1.000000, -1.000000, -1.000000</rdf:li>\n    </rdf:Seq>\n   </crs:PointColors>\n";
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    crs:PresetType="Normal"
    crs:Cluster=""
    crs:UUID="{UUID}"
    crs:SupportsAmount="False"
    crs:SupportsColor="True"
    crs:SupportsMonochrome="True"
    crs:SupportsHighDynamicRange="True"
    crs:SupportsNormalDynamicRange="True"
    crs:SupportsSceneReferred="True"
    crs:SupportsOutputReferred="True"
    crs:CameraModelRestriction=""
    crs:Copyright=""
    crs:ContactInfo=""
    crs:Version="15.0"
    crs:ProcessVersion="11.0"{attrs}
    crs:HasSettings="True">
   <crs:Name>
    <rdf:Alt>
     <rdf:li xml:lang="x-default">Calibration baseline</rdf:li>
    </rdf:Alt>
   </crs:Name>
   <crs:ShortName>
    <rdf:Alt>
     <rdf:li xml:lang="x-default"/>
    </rdf:Alt>
   </crs:ShortName>
   <crs:SortName>
    <rdf:Alt>
     <rdf:li xml:lang="x-default"/>
    </rdf:Alt>
   </crs:SortName>
   <crs:Group>
    <rdf:Alt>
     <rdf:li xml:lang="x-default">Calibration</rdf:li>
    </rdf:Alt>
   </crs:Group>
   <crs:Description>
    <rdf:Alt>
     <rdf:li xml:lang="x-default">Neutral baseline for camera colour calibration exports</rdf:li>
    </rdf:Alt>
   </crs:Description>
{curves}{points}  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_back_with_the_preset_importer() {
        let x = baseline_xmp();
        let p = lcc_engine::crs::preset_from_xmp(&x, "fallback").expect("preset parses");
        assert_eq!(p.name, "Calibration baseline");
        assert_eq!(p.group, "Calibration");
        let props = lcc_meta::parse_xmp(&x).unwrap().properties;
        assert_eq!(props.get("crs:PresetType").and_then(|v| v.first()).map(String::as_str), Some("Normal"));
        assert!(!props.contains_key("crs:CameraProfile"));
        // what the collector checks: the preset itself is at the baseline
        assert!(crate::dataset::baseline_problem(&props).is_none());
        // and it resets every slider the check refuses, so a photo it was applied to passes
        let mut edited: std::collections::BTreeMap<String, Vec<String>> =
            crate::dataset::baseline_sliders().map(|k| (format!("crs:{k}"), vec!["7".into()])).collect();
        edited.insert("crs:PointColors".into(), vec!["0.5, 0.2, 0.1".into()]);
        for k in ["crs:HueAdjustmentMagenta", "crs:ColorGradeGlobalLum", "crs:RedHue", "crs:LensManualDistortionAmount", "crs:PointColors"] {
            assert!(edited.contains_key(k), "{k}");
        }
        assert!(crate::dataset::baseline_problem(&edited).is_some());
        edited.extend(props.clone());
        assert_eq!(crate::dataset::baseline_problem(&edited), None);
    }
}
