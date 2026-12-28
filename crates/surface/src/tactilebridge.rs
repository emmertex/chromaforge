use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::binding::Binding;
use crate::devices::PageGroup;
use crate::profile::{Page, Profile};
use crate::settings::{OsdPosition, SurfaceSettings, Tuning, hex_color};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TbKind {
    Adjustment,
    Command,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mapped {
    To(Binding, Option<&'static str>),
    Dropped(&'static str),
}

pub const ADJUSTMENTS: &[&str] = &[
    "Kelvin",
    "Tint",
    "Exposure",
    "Contrast",
    "Brightness",
    "Saturation",
    "Highlight",
    "Shadow",
    "White",
    "Black",
    "MasterToneX",
    "MasterToneY",
    "ShadowToneX",
    "ShadowToneY",
    "ShadowLightness",
    "MidtoneToneX",
    "MidtoneToneY",
    "MidtoneLightness",
    "HighlightToneX",
    "HighlightToneY",
    "HighlightLightness",
    "BWRed",
    "BWYellow",
    "BWGreen",
    "BWCyan",
    "BWBlue",
    "BWMagenta",
    "BWHighlightsHue",
    "BWHighlightsSat",
    "BWShadowsHue",
    "BWShadowsSat",
    "Clarity",
    "Structure",
    "Vignetting",
    "Distortion",
    "SharpnessFalloff",
    "LightFalloff",
    "Defringe",
    "UniformLight",
    "SharpeningAmount",
    "SharpeningRadius",
    "SharpeningThreshold",
    "SharpeningHalo",
    "NRLuminance",
    "NRDetail",
    "NRColor",
    "NRSinglePixel",
    "GrainImpact",
    "GrainGranularity",
    "MoireAmount",
    "MoirePattern",
    "LayerOpacity",
    "SpotRadius",
    "BrushSize",
    "BrushHardness",
    "BrushOpacity",
    "BrushFlow",
    "Zoom",
    "OverlayOpacity",
    "OverlayScale",
    "OverlayHorizontal",
    "OverlayVertical",
    "PenSize",
    "CERedHue",
    "CERedSat",
    "CERedLight",
    "CEOrangeHue",
    "CEOrangeSat",
    "CEOrangeLight",
    "CEYellowHue",
    "CEYellowSat",
    "CEYellowLight",
    "CEGreenHue",
    "CEGreenSat",
    "CEGreenLight",
    "CECyanHue",
    "CECyanSat",
    "CECyanLight",
    "CEBlueHue",
    "CEBlueSat",
    "CEBlueLight",
    "CEPurpleHue",
    "CEPurpleSat",
    "CEPurpleLight",
    "CEMagentaHue",
    "CEMagentaSat",
    "CEMagentaLight",
];

pub const COMMANDS: &[&str] = &[
    "ClearRating",
    "Rate1Star",
    "Rate2Stars",
    "Rate3Stars",
    "Rate4Stars",
    "Rate5Stars",
    "ColorTagNone",
    "ColorTagRed",
    "ColorTagOrange",
    "ColorTagYellow",
    "ColorTagGreen",
    "ColorTagBlue",
    "ColorTagPink",
    "ColorTagPurple",
    "PreviousImage",
    "NextImage",
    "FirstImage",
    "LastImage",
    "SelectAll",
    "DeselectAll",
    "InvertSelection",
    "SelectPrimaryOnly",
    "DeselectPrimary",
    "SelectSameColorTag",
    "SelectSameSequenceId",
    "SelectSameVariantPos",
    "PreviousSet",
    "NextSet",
    "PreviousCollection",
    "NextCollection",
    "Undo",
    "Redo",
    "ResetAdjustments",
    "CopyAdjustments",
    "ApplyAdjustments",
    "CopyAndApplyAdj",
    "AutoAdjust",
    "RotateLeft",
    "RotateRight",
    "SnapTo90",
    "NewEmptyLayer",
    "NewFilledLayer",
    "NewCloneLayer",
    "NewHealLayer",
    "RemoveLayer",
    "SelectLayerUp",
    "SelectLayerDown",
    "SelectBackground",
    "ToggleLayerOnOff",
    "InvertMask",
    "FillMask",
    "ClearMask",
    "RasterizeMask",
    "RefineMask",
    "FeatherMask",
    "LumaRange",
    "ToggleSelectionPoints",
    "ZoomIn",
    "ZoomOut",
    "ZoomToFit",
    "Zoom100",
    "Zoom200",
    "Zoom400",
    "IncreaseZoom",
    "DecreaseZoom",
    "ToggleMultiView",
    "ToggleExposureWarn",
    "ToggleFocusMask",
    "ToggleOverlay",
    "ToggleBeforeAfter",
    "ShowGuides",
    "ShowGrid",
    "RecipeProofing",
    "FullScreen",
    "SlideShow",
    "ShowHideViewer",
    "ShowHideBrowser",
    "ToggleTools",
    "SelectTool",
    "MoveTool",
    "PanTool",
    "ZoomInTool",
    "ZoomOutTool",
    "CropTool",
    "SwitchCropOrientation",
    "StraightenTool",
    "RotateFreehandTool",
    "SpotRemovalTool",
    "WBPickerTool",
    "ApplyNormalization",
    "PickNormTarget",
    "PickHighlightLevel",
    "PickShadowLevel",
    "PickCurvePoint",
    "PickLumaCurve",
    "PickColorCorrection",
    "DirectColorEditor",
    "PickSkinColor",
    "AddColorReadout",
    "DeleteColorReadout",
    "OverlayTool",
    "WatermarkTool",
    "FocusMeterTool",
    "PickFocusPoint",
    "LoupeTool",
    "KeystoneTool",
    "KeystoneVertical",
    "KeystoneHorizontal",
    "DrawMaskTool",
    "DrawHealTool",
    "DrawCloneTool",
    "EraseMaskTool",
    "LinearGradientTool",
    "RadialGradientTool",
    "Process",
    "ExportOriginals",
    "ExportVariants",
    "ImportImages",
    "Print",
    "EditAllSelected",
    "Rename",
    "NewVariant",
    "CloneVariant",
    "Delete",
    "MoveToTrash",
    "RegeneratePreviews",
    "SetCompareVariant",
    "ClearCompareVariant",
    "PickVariant",
    "PromoteVariant",
    "DemoteVariant",
    "ShowInLibrary",
    "ShowInFileSystem",
    "Capture",
    "CompositionMode",
    "LiveView",
    "AutoFocus",
    "AutoFocusFine",
    "ShutterSpeedUp",
    "ShutterSpeedDown",
    "ApertureUp",
    "ApertureDown",
    "ExposureBiasUp",
    "ExposureBiasDown",
    "ISOUp",
    "ISODown",
    "BWEnable",
    "ToggleGrading",
    "SelectPen",
    "SelectEraser",
    "PenBlack",
    "PenWhite",
    "PenRed",
    "PenYellow",
    "PenGreen",
    "PenBlue",
    "ToggleSelectImage",
    "NextGroup",
    "PreviousGroup",
    "NextImageImport",
    "PreviousImageImport",
    "FilterRatingNone",
    "FilterRating1Star",
    "FilterRating2Stars",
    "FilterRating3Stars",
    "FilterRating4Stars",
    "FilterRating5Stars",
    "FilterTagNone",
    "FilterTagRed",
    "FilterTagOrange",
    "FilterTagYellow",
    "FilterTagGreen",
    "FilterTagBlue",
    "FilterTagPink",
    "FilterTagPurple",
    "SelectUnrated",
    "Select1Star",
    "Select2Stars",
    "Select3Stars",
    "Select4Stars",
    "Select5Stars",
    "SelectTagNone",
    "SelectTagRed",
    "SelectTagOrange",
    "SelectTagYellow",
    "SelectTagGreen",
    "SelectTagBlue",
    "SelectTagPink",
    "SelectTagPurple",
    "AutoSync",
];

fn v(target: &str) -> Mapped {
    Mapped::To(Binding::value(target), None)
}
fn vn(target: &str, note: &'static str) -> Mapped {
    Mapped::To(Binding::value(target), Some(note))
}
fn c(command: &str) -> Mapped {
    Mapped::To(Binding::command(command), None)
}
fn cn(command: &str, note: &'static str) -> Mapped {
    Mapped::To(Binding::command(command), Some(note))
}
fn cp(command: &str, params: Value) -> Mapped {
    Mapped::To(Binding::command_with(command, params), None)
}
fn cpn(command: &str, params: Value, note: &'static str) -> Mapped {
    Mapped::To(Binding::command_with(command, params), Some(note))
}

const NO_LABEL: &str = "{app}'s colour labels are red, yellow, green, blue and purple (as Lightroom's)";
const C1_ONLY: &str = "a Capture One feature {app} does not have";
const TETHER: &str = "tethered capture is not in {app} yet";
const ANNOTATE: &str = "{app} has no annotations";

fn label_of(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "None" => "none",
        "Red" => "red",
        "Yellow" => "yellow",
        "Green" => "green",
        "Blue" => "blue",
        "Purple" => "purple",
        _ => return None,
    })
}

/// The count of a `<n>Star` / `<n>Stars` key name's end (1 to 5).
fn stars(rest: &str) -> Option<u32> {
    let mut chars = rest.chars();
    let n = chars.next()?.to_digit(10).filter(|n| (1..=5).contains(n))?;
    matches!(chars.as_str(), "Star" | "Stars").then_some(n)
}

pub fn map_key(key: &str) -> Mapped {
    if let Some(n) = key.strip_prefix("Rate").and_then(stars) {
        return cp("photo.rate", json!({"rating": n}));
    }
    if let Some(tag) = key.strip_prefix("ColorTag") {
        return label_of(tag).map_or(Mapped::Dropped(NO_LABEL), |l| cp("photo.label", json!({"label": l})));
    }
    if let Some(tag) = key.strip_prefix("FilterTag") {
        return label_of(tag)
            .map_or(Mapped::Dropped(NO_LABEL), |l| cp("library.filter", json!({"label": if l == "none" { Value::Null } else { json!(l) }})));
    }
    if let Some(tag) = key.strip_prefix("SelectTag") {
        return label_of(tag).map_or(Mapped::Dropped(NO_LABEL), |l| cp("library.selectBy", json!({"label": l})));
    }
    if key == "FilterRatingNone" {
        return cpn("library.filter", json!({"rating": 0, "ratingOp": "exactly"}), "shows unrated photos");
    }
    if let Some(n) = key.strip_prefix("FilterRating").and_then(stars) {
        return cp("library.filter", json!({"rating": n, "ratingOp": "atLeast"}));
    }
    if let Some(n) = key.strip_prefix("Select").and_then(stars) {
        return cp("library.selectBy", json!({"rating": n, "ratingOp": "eq"}));
    }
    if let Some(m) = map_mixer(key) {
        return m;
    }
    match key {
        "Kelvin" => v("wb.temp"),
        "Tint" => v("wb.tint"),
        "Exposure" => v("light.exposure"),
        "Contrast" => v("light.contrast"),
        "Brightness" => Mapped::Dropped("Lightroom and {app} have no Brightness slider (use Exposure, Whites or the Tone Curve)"),
        "Saturation" => v("color.saturation"),
        "Highlight" => v("light.highlights"),
        "Shadow" => v("light.shadows"),
        "White" => v("light.whites"),
        "Black" => v("light.blacks"),
        "MasterToneX" => vn("grading.global.hue", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "MasterToneY" => vn("grading.global.sat", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "ShadowToneX" => vn("grading.shadows.hue", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "ShadowToneY" => vn("grading.shadows.sat", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "ShadowLightness" => v("grading.shadows.lum"),
        "MidtoneToneX" => vn("grading.midtones.hue", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "MidtoneToneY" => vn("grading.midtones.sat", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "MidtoneLightness" => v("grading.midtones.lum"),
        "HighlightToneX" => vn("grading.highlights.hue", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "HighlightToneY" => vn("grading.highlights.sat", "Color Grading uses hue and saturation where Capture One's Color Balance uses x / y"),
        "HighlightLightness" => v("grading.highlights.lum"),
        "BWRed" => v("bw.red"),
        "BWYellow" => v("bw.yellow"),
        "BWGreen" => v("bw.green"),
        "BWCyan" => vn("bw.aqua", "Cyan is called Aqua in the B&W mixer"),
        "BWBlue" => v("bw.blue"),
        "BWMagenta" => v("bw.magenta"),
        "BWHighlightsHue" => vn("grading.highlights.hue", "B&W split toning is done with Color Grading"),
        "BWHighlightsSat" => vn("grading.highlights.sat", "B&W split toning is done with Color Grading"),
        "BWShadowsHue" => vn("grading.shadows.hue", "B&W split toning is done with Color Grading"),
        "BWShadowsSat" => vn("grading.shadows.sat", "B&W split toning is done with Color Grading"),
        "Clarity" => v("effects.clarity"),
        "Structure" => vn("effects.texture", "Texture is the closest to Capture One's Structure"),
        "Vignetting" => vn("vignette.amount", "post-crop vignette"),
        "Distortion" => v("optics.distortion"),
        "SharpnessFalloff" => Mapped::Dropped("{app} has no sharpness falloff correction"),
        "LightFalloff" => vn("optics.vignetting", "lens vignetting (light falloff) correction"),
        "Defringe" => vn("optics.defringePurple", "purple fringe amount"),
        "UniformLight" => Mapped::Dropped(C1_ONLY),
        "SharpeningAmount" => v("detail.sharpenAmount"),
        "SharpeningRadius" => v("detail.sharpenRadius"),
        "SharpeningThreshold" => vn("detail.sharpenMasking", "Masking is the closest to a sharpening threshold"),
        "SharpeningHalo" => Mapped::Dropped("{app} has no halo suppression slider"),
        "NRLuminance" => v("detail.nrLuminance"),
        "NRDetail" => v("detail.nrDetail"),
        "NRColor" => v("detail.nrColor"),
        "NRSinglePixel" => Mapped::Dropped("{app} has no single-pixel noise slider"),
        "GrainImpact" => v("grain.amount"),
        "GrainGranularity" => v("grain.size"),
        "MoireAmount" => vn("mask.moire", "moiré is a mask adjustment in {app} (as in Lightroom)"),
        "MoirePattern" => Mapped::Dropped("{app}'s moiré reduction has no pattern size"),
        "LayerOpacity" => vn("mask.amount", "a mask's Amount"),
        "SpotRadius" => vn("ui.removeSize", "the Remove brush size"),
        "BrushSize" => v("ui.brushSize"),
        "BrushHardness" => vn("ui.brushFeather", "Feather (softness). Turn the other way for harder"),
        "BrushOpacity" => Mapped::Dropped("{app} brushes have Size, Feather and Flow"),
        "BrushFlow" => v("ui.brushFlow"),
        "Zoom" => v("ui.zoom"),
        "OverlayOpacity" | "OverlayScale" | "OverlayHorizontal" | "OverlayVertical" | "OverlayTool" => Mapped::Dropped(C1_ONLY),
        "PenSize" => Mapped::Dropped(ANNOTATE),
        "ClearRating" => cp("photo.rate", json!({"rating": 0})),
        "PreviousImage" => c("library.previous"),
        "NextImage" => c("library.next"),
        "FirstImage" | "LastImage" => Mapped::Dropped("no {app} command jumps to the first or last photo yet"),
        "SelectAll" => c("library.selectAll"),
        "DeselectAll" => c("library.selectNone"),
        "InvertSelection" => Mapped::Dropped("no {app} command inverts the selection yet"),
        "SelectPrimaryOnly" | "DeselectPrimary" | "SelectSameColorTag" | "SelectSameSequenceId" | "SelectSameVariantPos" => Mapped::Dropped(C1_ONLY),
        "PreviousSet" | "NextSet" | "PreviousCollection" | "NextCollection" => Mapped::Dropped(C1_ONLY),
        "SelectUnrated" => cp("library.selectBy", json!({"rating": 0, "ratingOp": "eq"})),
        "Undo" => c("edit.undo"),
        "Redo" => c("edit.redo"),
        "ResetAdjustments" => c("develop.reset"),
        "CopyAdjustments" => c("develop.copy"),
        "ApplyAdjustments" => c("develop.paste"),
        "CopyAndApplyAdj" => cn("develop.sync", "copies the active photo's settings to the other selected photos"),
        "AutoAdjust" => c("develop.auto"),
        "RotateLeft" => c("photo.rotateLeft"),
        "RotateRight" => c("photo.rotateRight"),
        "SnapTo90" => Mapped::To(Binding::command_with("develop.resetControl", json!({"control": "crop.angle"})), Some("straightens back to 0°")),
        "NewEmptyLayer" => cpn("mask.add", json!({"kind": "brush"}), "a new brush mask"),
        "NewFilledLayer" => {
            cpn("mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 1.0, "ry": 1.0, "feather": 0.0}), "a new mask over the whole photo")
        }
        "NewCloneLayer" | "NewHealLayer" | "DrawHealTool" | "DrawCloneTool" | "SpotRemovalTool" => {
            cn("panel.remove", "the Remove tool (heal and clone)")
        }
        "RemoveLayer" => cn("mask.delete", "deletes the selected mask"),
        "SelectLayerUp" => cn("surface.maskPrevious", "selects the mask above"),
        "SelectLayerDown" => cn("surface.maskNext", "selects the mask below"),
        "SelectBackground" => Mapped::To(Binding::command_with("mask.select", json!({"id": null})), Some("deselects the mask")),
        "ToggleLayerOnOff" => cn("mask.visible", "shows or hides the selected mask"),
        "InvertMask" => c("mask.invert"),
        "FillMask" | "ClearMask" | "RasterizeMask" | "FeatherMask" => Mapped::Dropped(C1_ONLY),
        "RefineMask" => Mapped::Dropped("Refine runs on a mask's own component in {app}"),
        "LumaRange" => cpn("mask.add", json!({"kind": "luminanceRange"}), "a new luminance range mask"),
        "ToggleSelectionPoints" => cn("view.maskPins", "mask pins"),
        "ZoomIn" | "IncreaseZoom" | "ZoomInTool" => c("view.zoomIn"),
        "ZoomOut" | "DecreaseZoom" | "ZoomOutTool" => c("view.zoomOut"),
        "ZoomToFit" => c("view.zoomFit"),
        "Zoom100" => c("view.zoom100"),
        "Zoom200" => cp("view.navigate", json!({"zoom": {"percent": 200}})),
        "Zoom400" => cp("view.navigate", json!({"zoom": {"percent": 400}})),
        "ToggleMultiView" => cn("view.survey", "Survey view"),
        "ToggleExposureWarn" => cn("view.clipping", "clipping warnings"),
        "ToggleFocusMask" => Mapped::Dropped("{app} has no focus mask yet"),
        "ToggleOverlay" | "WatermarkTool" => Mapped::Dropped(C1_ONLY),
        "ToggleBeforeAfter" => c("view.beforeAfter"),
        "ShowGuides" | "ShowGrid" => cn("view.cropOverlay", "cycles the crop overlay"),
        "RecipeProofing" => cn("view.softProof", "soft proofing"),
        "FullScreen" => c("view.fullScreenPreview"),
        "SlideShow" => c("view.slideshow"),
        "ShowHideViewer" => Mapped::Dropped(C1_ONLY),
        "ShowHideBrowser" => cn("panel.bottom", "the filmstrip"),
        "ToggleTools" => cn("panel.edit", "opens or closes the Edit panel"),
        "SelectTool" | "MoveTool" | "PanTool" => cn("tool.none", "no tool: click and drag pans"),
        "CropTool" | "StraightenTool" | "RotateFreehandTool" => cn("panel.crop", "Crop & Rotate (straighten there)"),
        "SwitchCropOrientation" => c("crop.rotateAspect"),
        "WBPickerTool" => c("tool.wbPicker"),
        "ApplyNormalization" | "PickNormTarget" | "PickSkinColor" | "AddColorReadout" | "DeleteColorReadout" => Mapped::Dropped(C1_ONLY),
        "PickHighlightLevel" | "PickShadowLevel" | "PickCurvePoint" | "PickLumaCurve" | "PickColorCorrection" => {
            Mapped::Dropped("{app}'s targeted adjustment works on the photo with the pointer")
        }
        "DirectColorEditor" => cn("view.colorMixer", "the Color Mixer (Point Color is a tab there)"),
        "FocusMeterTool" | "PickFocusPoint" => Mapped::Dropped(C1_ONLY),
        "LoupeTool" => cn("view.zoomToggle", "zooms to 100 % and back"),
        "KeystoneTool" => cn("tool.guidedUpright", "Guided Upright"),
        "KeystoneVertical" => cpn("geometry.upright", json!({"mode": "vertical"}), "Upright: Vertical"),
        "KeystoneHorizontal" => cpn("geometry.upright", json!({"mode": "level"}), "Upright: Level"),
        "DrawMaskTool" => c("tool.brush"),
        "EraseMaskTool" => cn("brush.erase", "erases while the key is held, like Alt"),
        "LinearGradientTool" => c("tool.linear"),
        "RadialGradientTool" => c("tool.radial"),
        "Process" | "ExportOriginals" | "ExportVariants" => cn("dialog.export", "the Export dialog"),
        "ImportImages" => c("file.addPhotos"),
        "Print" => cn("dialog.contactSheet", "{app} prints contact sheets as PDF"),
        "EditAllSelected" => cn("develop.autoSync", "Auto Sync: edits change every selected photo"),
        "Rename" => c("dialog.rename"),
        "NewVariant" | "CloneVariant" => cn("photo.virtualCopy", "a virtual copy"),
        "Delete" | "MoveToTrash" => cn("photo.delete", "moves to Recently Deleted"),
        "RegeneratePreviews" => c("library.buildPreviews"),
        "SetCompareVariant" => cn("photo.setReference", "the reference photo"),
        "ClearCompareVariant" => Mapped::Dropped(C1_ONLY),
        "PickVariant" => cn("photo.pick", "flags as Pick"),
        "PromoteVariant" => cn("stack.moveUp", "one place up in the stack"),
        "DemoteVariant" => cn("stack.moveDown", "one place down in the stack"),
        "ShowInLibrary" => cn("view.back", "back to the grid"),
        "ShowInFileSystem" => c("app.showInFinder"),
        "Capture" | "CompositionMode" | "LiveView" | "AutoFocus" | "AutoFocusFine" | "ShutterSpeedUp" | "ShutterSpeedDown" | "ApertureUp"
        | "ApertureDown" | "ExposureBiasUp" | "ExposureBiasDown" | "ISOUp" | "ISODown" => Mapped::Dropped(TETHER),
        "BWEnable" => c("develop.treatment"),
        "ToggleGrading" => Mapped::Dropped("Capture One's grading switch has no single {app} counterpart"),
        "SelectPen" | "SelectEraser" | "PenBlack" | "PenWhite" | "PenRed" | "PenYellow" | "PenGreen" | "PenBlue" => Mapped::Dropped(ANNOTATE),
        "ToggleSelectImage" | "NextGroup" | "PreviousGroup" | "NextImageImport" | "PreviousImageImport" => {
            Mapped::Dropped("these sent keystrokes to Capture One's import window; {app}'s import dialog takes the keyboard directly")
        }
        "AutoSync" => Mapped::To(Binding::ApplyToSelected, Some("dials change every selected photo")),
        _ => Mapped::Dropped("not a TactileBridge action {app} knows"),
    }
}

fn map_mixer(key: &str) -> Option<Mapped> {
    let rest = key.strip_prefix("CE")?;
    let (band, field) =
        ["Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Magenta"].iter().find_map(|b| rest.strip_prefix(b).map(|f| (*b, f)))?;
    let field = match field {
        "Hue" => "hue",
        "Sat" => "sat",
        "Light" => "lum",
        _ => return None,
    };
    let lc = if band == "Cyan" { "aqua".to_string() } else { band.to_ascii_lowercase() };
    let target = format!("mixer.{lc}.{field}");
    Some(if band == "Cyan" {
        Mapped::To(Binding::value(&target), Some("Cyan is called Aqua in the colour mixer"))
    } else {
        Mapped::To(Binding::value(&target), None)
    })
}

pub fn kind_of(key: &str) -> Option<TbKind> {
    if ADJUSTMENTS.contains(&key) {
        Some(TbKind::Adjustment)
    } else if COMMANDS.contains(&key) {
        Some(TbKind::Command)
    } else {
        None
    }
}

pub fn binding_of(key: &str) -> Option<Binding> {
    match map_key(key) {
        Mapped::To(b, _) => Some(b),
        Mapped::Dropped(_) => None,
    }
}

pub fn context_of(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "default" => "default",
        "Select" => "develop",
        "Crop" => "crop",
        "Draw Mask" | "Erase Mask" => "masking.mask.brush",
        "Draw Healing Mask" => "remove",
        "Direct Color Editor" => "develop.mixer",
        "Import" => "dialog.import",
        "Export" | "Process" => "dialog.export",
        _ => return None,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReportLine {
    pub from: String,
    pub to: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub mapped: Vec<ReportLine>,
    pub dropped: Vec<ReportLine>,
}

impl Report {
    fn note(&mut self, from: String, key: &str) -> Option<Binding> {
        match map_key(key) {
            Mapped::To(b, note) => {
                self.mapped.push(ReportLine { from, to: b.describe(), note: note.unwrap_or_default().to_string() });
                Some(b)
            }
            Mapped::Dropped(why) => {
                self.dropped.push(ReportLine { from, to: String::new(), note: why.to_string() });
                None
            }
        }
    }
}

// every name is looked up as `camelCase`, else `PascalCase` (see `field`)
fn num(v: &Value, k: &str) -> Option<f64> {
    field(v, k).and_then(Value::as_f64).filter(|f| f.is_finite())
}
fn int(v: &Value, k: &str) -> Option<u32> {
    num(v, k).filter(|f| *f >= 0.0).map(|f| f.min(f64::from(u32::MAX)) as u32)
}
fn boolean(v: &Value, k: &str) -> Option<bool> {
    field(v, k).and_then(Value::as_bool)
}
fn string<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    field(v, k).and_then(Value::as_str)
}
fn field<'a>(v: &'a Value, camel: &str) -> Option<&'a Value> {
    v.get(camel).or_else(|| {
        let mut c = camel.chars();
        let pascal: String = c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default();
        v.get(pascal)
    })
}

pub fn import_settings(s: &mut SurfaceSettings, text: &str) -> Result<Report, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("not a TactileBridge settings file: {e}"))?;
    if !root.is_object() {
        return Err("not a TactileBridge settings file".into());
    }
    let mut r = Report::default();
    let line = |r: &mut Report, from: &str, to: &str, note: &str| r.mapped.push(ReportLine { from: from.into(), to: to.into(), note: note.into() });
    if let Some(c) = field(&root, "controls") {
        if let Some(x) = num(c, "globalSpeedMultiplier") {
            s.motion.speed = x;
            line(&mut r, "Global speed", "Dial Feel ▸ Speed", "");
        }
        if let Some(x) = num(c, "globalAccelerationMultiplier") {
            s.motion.acceleration = x;
            line(&mut r, "Global acceleration", "Dial Feel ▸ Acceleration", "");
        }
        if let Some(x) = boolean(c, "invertDirection") {
            s.motion.invert = x;
            line(&mut r, "Invert dial direction", "Dial Feel ▸ Turn every dial the other way", "");
        }
        if let Some(x) = boolean(c, "enableEchoSuppression") {
            s.transport.echo_suppression = x;
            line(&mut r, "Echo suppression", "Editing ▸ Keep the surface's readout steady while turning", "");
        }
        if let Some(x) = int(c, "echoSuppressionMs") {
            // kept in the file; nothing reads it
            s.transport.echo_suppression_ms = x;
            r.dropped.push(ReportLine {
                from: "Echo suppression time".into(),
                to: String::new(),
                note: "{app} holds the readout until the movement is applied; it has no set time".into(),
            });
        }
        if let Some(Value::Object(profiles)) = field(c, "adjustmentProfiles") {
            for (key, t) in profiles {
                let from = format!("Tuning: {key}");
                let d = Tuning::default();
                let tuning = Tuning {
                    speed: num(t, "speedMultiplier").unwrap_or(d.speed),
                    acceleration: num(t, "accelerationMultiplier").unwrap_or(d.acceleration),
                    acceleration_min: num(t, "accelerationMin").unwrap_or(d.acceleration_min),
                    acceleration_max: num(t, "accelerationMax").unwrap_or(d.acceleration_max),
                    fast_ms: int(t, "fastThresholdMs").unwrap_or(d.fast_ms),
                    slow_ms: int(t, "slowThresholdMs").unwrap_or(d.slow_ms),
                    invert: boolean(t, "invertDirection").unwrap_or(false),
                }
                .sanitized();
                if tuning == Tuning::default() {
                    // the file says the normal feel: a shipped override of the value (Temp's) goes
                    let says =
                        ["speedMultiplier", "accelerationMultiplier", "accelerationMin", "accelerationMax"].iter().any(|k| num(t, k).is_some())
                            || ["fastThresholdMs", "slowThresholdMs"].iter().any(|k| int(t, k).is_some())
                            || boolean(t, "invertDirection").is_some();
                    if says
                        && let Some(Binding::Value { target }) = binding_of(key)
                        && s.tuning.remove(&target).is_some()
                    {
                        r.mapped.push(ReportLine { from, to: format!("Tuning: {target}"), note: "the normal dial feel".into() });
                    }
                    continue;
                }
                let Some(Binding::Value { target }) = binding_of(key) else {
                    r.dropped.push(ReportLine { from, to: String::new(), note: "no {app} value to tune".into() });
                    continue;
                };
                r.mapped.push(ReportLine { from, to: format!("Tuning: {target}"), note: String::new() });
                s.tuning.insert(target, tuning);
            }
        }
    }
    if let Some(b) = field(&root, "bridge") {
        if let Some(x) = int(b, "flushIntervalMs") {
            s.transport.flush_ms = x;
            line(&mut r, "Flush interval", "Editing ▸ Apply movement every", "");
        }
        for k in ["idleReconcileDelayMs", "stateRetentionMs", "periodicValuePollMs", "enableCoalescingDiagnostics"] {
            if field(b, k).is_some() {
                r.dropped.push(ReportLine {
                    from: format!("Bridge: {k}"),
                    to: String::new(),
                    note: "{app} pushes its values to the surface; there is nothing to poll or reconcile".into(),
                });
            }
        }
    }
    if let Some(h) = field(&root, "hardware") {
        if let Some(x) = boolean(h, "enableHapticFeedback") {
            s.look.haptics = x;
        }
        if let Some(x) = boolean(h, "enableLedIndicator") {
            s.look.show_values = x;
            line(&mut r, "LED value indicator", "Surface ▸ Show values on the keys and the dial display", "");
        }
    }
    if let Some(o) = field(&root, "osd") {
        if let Some(x) = boolean(o, "enabled") {
            use crate::settings::OsdMode;
            if !x {
                s.osd.set_mode(OsdMode::Off);
            } else if s.osd.mode == OsdMode::Off {
                s.osd.set_mode(OsdMode::default());
            }
        }
        if let Some(x) = num(o, "opacity") {
            s.osd.opacity = x;
        }
        if let Some(x) = string(o, "backgroundColor") {
            s.osd.background = hex_color(x, "#202020");
        }
        if let Some(x) = int(o, "displayTimeMs") {
            s.osd.display_ms = x;
        }
        if let Some(p) = string(o, "position") {
            s.osd.position = match p {
                "DownLow" => OsdPosition::BottomEdge,
                "Up" => OsdPosition::Top,
                "UpHigh" => OsdPosition::TopEdge,
                _ => OsdPosition::Bottom,
            };
        }
        line(&mut r, "On-screen display", "On-Screen Readout", "drawn inside the {app} window");
    }
    if let Some(c) = field(&root, "pluginColors") {
        if let Some(x) = string(c, "backgroundColor") {
            s.look.background = hex_color(x, "#000000");
        }
        if let Some(x) = string(c, "foregroundColor") {
            s.look.foreground = hex_color(x, "#FFFFFF");
        }
        line(&mut r, "Plugin colours", "Surface ▸ Key background, Key text", "");
    }
    if let Some(x) = field(&root, "toolSwitching").and_then(|t| boolean(t, "enabled")) {
        s.follow_context = x;
        line(&mut r, "Automatic tool switching", "Pages That Follow the App", "");
    }
    if let Some(a) = field(&root, "autoSync") {
        if let Some(x) = boolean(a, "enabled") {
            s.apply_to_selected = x;
        }
        if let Some(x) = int(a, "idleTimeoutMs") {
            s.transport.gesture_end_ms = x;
        }
        line(&mut r, "Auto Sync", "Editing ▸ Dials change every selected photo", "one undo step per dial gesture");
        if field(a, "copyApplyDelayMs").is_some() {
            r.dropped.push(ReportLine {
                from: "Auto Sync: copy-apply delay".into(),
                to: String::new(),
                note: "{app} applies to the selection directly".into(),
            });
        }
    }
    if let Some(Value::Object(ctx)) = field(&root, "toolContext").and_then(|t| field(t, "contexts")) {
        let mut p = crate::defaults::profiles().into_iter().find(|p| p.name == "Default").unwrap_or_default();
        p.name = unique_name(s, "TactileBridge");
        p.description = "Imported from TactileBridge".into();
        let mut taken: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (tool, m) in ctx {
            let Some(context) = context_of(tool) else {
                r.dropped.push(ReportLine { from: format!("Tool context: {tool}"), to: String::new(), note: "no matching {app} context".into() });
                continue;
            };
            let mut bindings = BTreeMap::new();
            // a slot's place in the list says which key or dial it is: an empty one keeps its place
            let list = |name: &str| field(m, name).and_then(Value::as_array).cloned().unwrap_or_default();
            let buttons = list("buttons").into_iter().enumerate().map(|(i, k)| (format!("key.{}", i.saturating_add(1)), k));
            let encoders = list("encoders").into_iter().enumerate().map(|(i, k)| {
                let slot = ["roller", "dial"].get(i).map_or_else(|| format!("dial {}", i.saturating_add(1)), |s| (*s).to_string());
                (slot, k)
            });
            for (slot, k) in buttons.chain(encoders) {
                let Some(k) = k.as_str() else { continue };
                let from = format!("{tool}: {slot} ({k})");
                if crate::devices::find_control(&slot).is_none() {
                    r.dropped.push(ReportLine { from, to: String::new(), note: "the console has no such control".into() });
                } else if let Some(b) = r.note(from, k) {
                    bindings.insert(slot, b);
                }
            }
            let name = if tool == "default" { "Tool: Default".to_string() } else { format!("Tool: {tool}") };
            let everyday = tool == "default" || tool == "Select";
            let page = Page { name: name.clone(), groups: Vec::new(), bindings, auto: !everyday };
            if everyday {
                let at = if tool == "default" { 0 } else { usize::from(p.pages.first().is_some_and(|f| f.name == "Tool: Default")) };
                p.pages.insert(at.min(p.pages.len()), page);
                if tool == "default" {
                    p.contexts.insert("default".into(), vec![name]);
                }
            } else {
                p.pages.push(page);
                if taken.insert(context.to_string()) {
                    p.contexts.insert(context.to_string(), vec![name]);
                } else {
                    p.contexts.entry(context.to_string()).or_default().push(name);
                }
            }
        }
        p.sanitize();
        s.profile = p.name.clone();
        s.profiles.push(p);
    }
    s.sanitize();
    Ok(r)
}

fn unique_name(s: &SurfaceSettings, base: &str) -> String {
    let mut names = crate::profile::UniqueNames::default();
    for p in &s.profiles {
        names.claim(&p.name);
    }
    names.claim(base)
}

/// How much of an `.lp5`'s lists is read (a file with more says so in the report).
const MAX_LP5_MODES: usize = 16;
const MAX_LP5_WORKSPACES: usize = 16;
const MAX_LP5_PAGES: usize = 64;
const MAX_LP5_CONTROLS: usize = 64;

pub fn import_lp5(bytes: &[u8]) -> Result<(Profile, Report), String> {
    let info = crate::zip::read_member(bytes, "ProfileInfo.json")?;
    let text = String::from_utf8_lossy(&info);
    let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("ProfileInfo.json can't be read: {e}"))?;
    let device = root.get("deviceType").and_then(Value::as_str).unwrap_or("");
    let name = root.get("displayName").and_then(Value::as_str).unwrap_or("Imported").trim();
    let mut profile = Profile { name: if name.is_empty() { "Imported".into() } else { name.to_string() }, ..Default::default() };
    let mut report = Report::default();
    let workspaces = root.pointer("/layout/layoutModes").and_then(Value::as_array).cloned().unwrap_or_default();
    // how much is read of each list, and whether any was longer
    let (mut modes_cut, mut spaces_cut, mut pages_cut, mut controls_cut) = (false, false, false, false);
    fn first<'a>(list: Option<&'a Vec<Value>>, max: usize, cut: &mut bool) -> impl Iterator<Item = &'a Value> {
        *cut |= list.is_some_and(|l| l.len() > max);
        list.into_iter().flatten().take(max)
    }
    for mode in first(Some(&workspaces), MAX_LP5_MODES, &mut modes_cut) {
        for ws in first(mode.get("workspaces").and_then(Value::as_array), MAX_LP5_WORKSPACES, &mut spaces_cut) {
            for (pages_key, rotate) in [("pressPages", false), ("rotatePages", true)] {
                for page in first(ws.get(pages_key).and_then(Value::as_array), MAX_LP5_PAGES, &mut pages_cut) {
                    let pname = page.get("displayName").and_then(Value::as_str).unwrap_or("Page").to_string();
                    let is_pads = !rotate && device == "Loupedeck71";
                    let mut bindings = BTreeMap::new();
                    for ctl in first(page.get("controls").and_then(Value::as_array), MAX_LP5_CONTROLS, &mut controls_cut) {
                        let action = ctl.get(if rotate { "rotateAction" } else { "pressAction" }).and_then(Value::as_str).unwrap_or("");
                        if action.is_empty() {
                            continue;
                        }
                        let dropped = |report: &mut Report, what: String, note: &str| {
                            report.dropped.push(ReportLine { from: what, to: String::new(), note: note.to_string() });
                        };
                        let (Some(id), Some(key)) =
                            (ctl.get("controlId").and_then(Value::as_u64), action.rsplit("___").next().filter(|k| !k.is_empty() && *k != action))
                        else {
                            dropped(&mut report, format!("{pname}: {action}"), "not an action that can be brought over");
                            continue;
                        };
                        let number = id.saturating_add(1);
                        let slot = match (rotate, device, id) {
                            (true, _, 0) => "roller".to_string(),
                            (true, _, 1) => "dial".to_string(),
                            (true, _, _) => format!("dial {number}"),
                            (false, "Loupedeck71", _) => format!("pad.{number}"),
                            (false, _, _) => format!("key.{number}"),
                        };
                        let from = format!("{pname}: {slot} ({key})");
                        if crate::devices::find_control(&slot).is_none() {
                            dropped(&mut report, from, "the console has no such control");
                        } else if bindings.contains_key(&slot) || (is_pads && profile.base.contains_key(&slot)) {
                            dropped(&mut report, from, "an earlier one already uses this button or dial");
                        } else if let Some(b) = report.note(from, key) {
                            bindings.insert(slot, b);
                        }
                    }
                    if is_pads {
                        profile.base.extend(bindings);
                    } else {
                        let group = if rotate { PageGroup::Dials } else { PageGroup::Keys };
                        profile.pages.push(Page { name: pname, groups: vec![group], bindings, auto: false });
                    }
                }
            }
        }
    }
    for (cut, what, max) in [
        (modes_cut, "Layout modes", MAX_LP5_MODES),
        (spaces_cut, "Workspaces", MAX_LP5_WORKSPACES),
        (pages_cut, "Pages", MAX_LP5_PAGES),
        (controls_cut, "Controls on a page", MAX_LP5_CONTROLS),
    ] {
        if cut {
            report.dropped.push(ReportLine { from: what.into(), to: String::new(), note: format!("only the first {max} are read") });
        }
    }
    if profile.pages.is_empty() && profile.base.is_empty() {
        return Err("the profile has no pages".into());
    }
    profile.sanitize();
    Ok((profile, report))
}

pub fn mapping_table() -> Vec<(TbKind, &'static str, Mapped)> {
    ADJUSTMENTS.iter().map(|k| (TbKind::Adjustment, *k, map_key(k))).chain(COMMANDS.iter().map(|k| (TbKind::Command, *k, map_key(k)))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::tests::make_zip;

    #[test]
    fn every_tactilebridge_action_is_mapped_or_explained() {
        for (kind, key, m) in mapping_table() {
            match m {
                Mapped::To(Binding::Value { target }, _) => {
                    assert_eq!(kind, TbKind::Adjustment, "{key}");
                    assert!(crate::targets::target_spec(&target).is_some(), "{key} → unknown target {target}");
                }
                Mapped::To(Binding::Command { command, params }, _) => {
                    assert!(command.contains('.'), "{key} → {command}");
                    assert!(params.is_null() || params.is_object(), "{key}");
                }
                Mapped::To(_, _) => {}
                Mapped::Dropped(why) => assert!(!why.is_empty(), "{key}"),
            }
        }
        assert_eq!(map_key("Rate3Stars"), Mapped::To(Binding::command_with("photo.rate", json!({"rating": 3})), None));
        assert!(matches!(map_key("ColorTagOrange"), Mapped::Dropped(_)));
        assert_eq!(binding_of("CECyanSat"), Some(Binding::value("mixer.aqua.sat")));
        assert_eq!(binding_of("Select4Stars"), Some(Binding::command_with("library.selectBy", json!({"rating": 4, "ratingOp": "eq"}))));
        assert_eq!(binding_of("SelectTool"), Some(Binding::command("tool.none")), "Select… families don't swallow tools");
        assert_eq!(binding_of("SelectAll"), Some(Binding::command("library.selectAll")));
        assert!(matches!(map_key("Bogus"), Mapped::Dropped(_)));
        let mapped = mapping_table().iter().filter(|(_, _, m)| matches!(m, Mapped::To(..))).count();
        assert!(mapped > 120, "{mapped}");
    }

    #[test]
    fn settings_import_brings_tuning_osd_colours_and_contexts() {
        let tb = r##"{
          "bridge": {"flushIntervalMs": 20, "idleReconcileDelayMs": 120},
          "controls": {"globalSpeedMultiplier": 1.5, "invertDirection": true, "echoSuppressionMs": 150,
            "adjustmentProfiles": {"Kelvin": {"speedMultiplier": 0.3}, "Exposure": {"speedMultiplier": 0.49, "fastThresholdMs": 1}, "PenSize": {"speedMultiplier": 2}}},
          "hardware": {"enableLedIndicator": false},
          "osd": {"enabled": true, "opacity": 0.6, "position": "Up", "displayTimeMs": 1800, "backgroundColor": "#202020"},
          "pluginColors": {"backgroundColor": "#101010", "foregroundColor": "ff7800"},
          "toolSwitching": {"enabled": false},
          "autoSync": {"enabled": true, "idleTimeoutMs": 1500, "copyApplyDelayMs": 100},
          "toolContext": {"contexts": {
            "Crop": {"buttons": ["SwitchCropOrientation", "ZoomIn", "ToggleOverlay"], "encoders": ["Zoom"]},
            "Draw Annotations": {"buttons": ["SelectPen"], "encoders": ["PenSize"]},
            "default": {"buttons": ["Rate5Stars", "Undo"], "encoders": ["Exposure", "Kelvin"]}
          }}
        }"##;
        let mut s = SurfaceSettings::default();
        let r = import_settings(&mut s, tb).unwrap();
        assert_eq!((s.motion.speed, s.motion.invert, s.transport.echo_suppression_ms, s.transport.flush_ms), (1.5, true, 150, 20));
        assert_eq!(s.tuning["wb.temp"].speed, 0.3);
        assert_eq!((s.tuning["light.exposure"].speed, s.tuning["light.exposure"].fast_ms), (0.49, 5), "clamped");
        assert!(!s.look.show_values);
        assert_eq!((s.osd.opacity, s.osd.position), (0.6, OsdPosition::Top));
        assert_eq!((s.look.background.as_str(), s.look.foreground.as_str()), ("#101010", "#FF7800"));
        assert!(!s.follow_context && s.apply_to_selected);
        assert_eq!(s.transport.gesture_end_ms, 1500);
        let p = s.active_profile().unwrap();
        assert_eq!(p.name, "TactileBridge");
        let crop = p.page("Tool: Crop").unwrap();
        assert_eq!(crop.bindings["key.1"], Binding::command("crop.rotateAspect"));
        assert_eq!(crop.bindings["roller"], Binding::value("ui.zoom"));
        assert!(!crop.bindings.contains_key("key.3"), "ToggleOverlay has no counterpart");
        assert_eq!(p.contexts["crop"], ["Tool: Crop"]);
        let def = p.page("Tool: Default").unwrap();
        assert_eq!(def.bindings["dial"], Binding::value("wb.temp"));
        assert!(!def.auto && p.pages[0].name == "Tool: Default", "TactileBridge's default layout is the first ordinary page");
        assert_eq!(p.contexts["default"], ["Tool: Default"]);
        assert!(p.page("Tool: Crop").unwrap().auto);
        assert!(r.dropped.iter().any(|l| l.from.contains("Draw Annotations")));
        assert!(r.dropped.iter().any(|l| l.from == "Tuning: PenSize"));
        assert!(r.dropped.iter().any(|l| l.from.contains("idleReconcileDelayMs")));
        import_settings(&mut s, tb).unwrap();
        assert!(s.profiles.iter().any(|p| p.name == "TactileBridge 2"));
    }

    #[test]
    fn junk_settings_are_errors() {
        let mut s = SurfaceSettings::default();
        assert!(import_settings(&mut s, "[").is_err());
        assert!(import_settings(&mut s, "[1]").is_err());
        let r = import_settings(
            &mut s,
            r#"{"controls": {"adjustmentProfiles": {"Exposure": {"speedMultiplier": "fast"}}, "globalSpeedMultiplier": null}}"#,
        )
        .unwrap();
        assert!(r.mapped.is_empty(), "nothing usable, nothing changed");
        assert_eq!(s, SurfaceSettings::default());
    }

    fn lp5(device: &str, press: Value, rotate: Value) -> Vec<u8> {
        let info = json!({"deviceType": device, "displayName": "Wedding", "layout": {"layoutModes": [{"workspaces": [{"pressPages": press, "rotatePages": rotate}]}]}});
        let text = format!("\u{feff}{info}");
        make_zip(&[("ProfileInfo.json", text.as_bytes(), true)])
    }

    #[test]
    fn lp5_profiles_become_pages() {
        let keypad = lp5(
            "Loupedeck70",
            json!([{"displayName": "Cull", "controls": [
                {"controlId": 0, "pressAction": "$CaptureOne___CaptureOneCmd___PreviousImage"},
                {"controlId": 5, "pressAction": "$CaptureOne___CaptureOneCmd___Rate5Stars"},
                {"controlId": 8, "pressAction": "$CaptureOne___CaptureOneCmd___ColorTagOrange"}]}]),
            json!([]),
        );
        let (p, r) = import_lp5(&keypad).unwrap();
        assert_eq!(p.name, "Wedding");
        let cull = p.page("Cull").unwrap();
        assert_eq!(cull.groups, [PageGroup::Keys]);
        assert_eq!(cull.bindings["key.1"], Binding::command("library.previous"));
        assert_eq!(cull.bindings["key.6"], Binding::command_with("photo.rate", json!({"rating": 5})));
        assert_eq!(r.dropped.len(), 1);
        let dialpad = lp5(
            "Loupedeck71",
            json!([{"displayName": "Buttons", "controls": [{"controlId": 0, "pressAction": "$CaptureOne___CaptureOneCmd___CopyAdjustments"}]}]),
            json!([{"displayName": "HDR", "controls": [
                {"controlId": 0, "rotateAction": "$CaptureOne___CaptureOneAdj___Highlight"},
                {"controlId": 1, "rotateAction": "$CaptureOne___CaptureOneAdj___Shadow"}]}]),
        );
        let (p, _) = import_lp5(&dialpad).unwrap();
        assert_eq!(p.base["pad.1"], Binding::command("develop.copy"));
        let hdr = p.page("HDR").unwrap();
        assert_eq!(
            (hdr.groups.as_slice(), &hdr.bindings["dial"], &hdr.bindings["roller"]),
            ([PageGroup::Dials].as_slice(), &Binding::value("light.shadows"), &Binding::value("light.highlights"))
        );
        assert!(import_lp5(b"not a zip").is_err());
        assert!(import_lp5(&make_zip(&[("ProfileInfo.json", b"{\"layout\": 5}", false)])).is_err());
    }

    #[test]
    fn a_pascal_case_settings_file_is_read_all_the_way_down() {
        let tb = r##"{
          "Bridge": {"FlushIntervalMs": 20},
          "Controls": {"GlobalSpeedMultiplier": 1.5, "InvertDirection": true,
            "AdjustmentProfiles": {"Exposure": {"SpeedMultiplier": 0.5, "FastThresholdMs": 30}}},
          "Hardware": {"EnableLedIndicator": false},
          "Osd": {"Opacity": 0.6, "Position": "Up", "DisplayTimeMs": 1800, "BackgroundColor": "#303030"},
          "PluginColors": {"ForegroundColor": "ff7800"},
          "ToolSwitching": {"Enabled": false},
          "AutoSync": {"Enabled": true, "IdleTimeoutMs": 1500}
        }"##;
        let mut s = SurfaceSettings::default();
        import_settings(&mut s, tb).unwrap();
        assert_eq!((s.transport.flush_ms, s.motion.speed, s.motion.invert), (20, 1.5, true));
        assert_eq!((s.tuning["light.exposure"].speed, s.tuning["light.exposure"].fast_ms), (0.5, 30));
        assert!(!s.look.show_values);
        assert_eq!((s.osd.opacity, s.osd.position, s.osd.display_ms, s.osd.background.as_str()), (0.6, OsdPosition::Top, 1800, "#303030"));
        assert_eq!(s.look.foreground, "#FF7800");
        assert!(!s.follow_context && s.apply_to_selected);
        assert_eq!(s.transport.gesture_end_ms, 1500);
    }

    fn contexts(default: Value) -> (SurfaceSettings, Report) {
        let mut s = SurfaceSettings::default();
        let r = import_settings(&mut s, &json!({"toolContext": {"contexts": {"default": default}}}).to_string()).unwrap();
        (s, r)
    }

    #[test]
    fn an_empty_slot_keeps_the_later_keys_and_dials_in_place() {
        let (s, _) = contexts(json!({"buttons": [null, "Undo", 7, "Redo"], "encoders": [null, "Kelvin"]}));
        let page = s.active_profile().unwrap().page("Tool: Default").unwrap();
        assert_eq!(page.bindings.keys().collect::<Vec<_>>(), ["dial", "key.2", "key.4"]);
    }

    #[test]
    fn controls_the_console_does_not_have_are_reported_not_mapped() {
        let (s, r) = contexts(json!({"encoders": ["Exposure", "Kelvin", "Tint", "Contrast"]}));
        let page = s.active_profile().unwrap().page("Tool: Default").unwrap();
        assert_eq!(page.bindings.keys().collect::<Vec<_>>(), ["dial", "roller"]);
        assert_eq!((r.mapped.len(), r.dropped.len()), (2, 2), "{r:?}");
        // the same from a profile file, also with a control number at the end of the range
        let control = |id: u64| json!({"controlId": id, "pressAction": "a___Undo", "rotateAction": "a___Exposure"});
        let ids = json!([control(2), control(u64::MAX), control(9)]);
        for device in ["Loupedeck70", "Loupedeck71"] {
            let file = lp5(device, json!([{"displayName": "P", "controls": ids}]), json!([{"displayName": "R", "controls": ids}]));
            let (p, r) = import_lp5(&file).unwrap();
            for c in p.base.keys().chain(p.pages.iter().flat_map(|pg| pg.bindings.keys())) {
                assert!(crate::devices::find_control(c).is_some(), "{device}: {c}");
            }
            assert!(r.dropped.len() >= 3, "{device}: {r:?}");
        }
    }

    #[test]
    fn what_a_profile_file_leaves_out_is_reported() {
        let page = |name: &str, action: &str| json!({"displayName": name, "controls": [{"controlId": 0, "pressAction": action}]});
        // an action that names no key
        let (_, r) = import_lp5(&lp5("Loupedeck70", json!([page("A", "a___Undo"), page("B", "SomethingElse")]), json!([]))).unwrap();
        assert_eq!(r.dropped.len(), 1, "{r:?}");
        // more pages than are read
        let many: Vec<Value> = (0..70).map(|i| page(&format!("P{i}"), "a___Undo")).collect();
        let (p, r) = import_lp5(&lp5("Loupedeck70", json!(many), json!([]))).unwrap();
        assert_eq!(p.pages.len(), 64);
        assert!(r.dropped.iter().any(|l| l.note.contains("64")), "{r:?}");
        // two pages of pad buttons: the first keeps them, and the second is not said to be mapped
        let (p, r) = import_lp5(&lp5("Loupedeck71", json!([page("A", "a___Undo"), page("B", "a___Redo")]), json!([]))).unwrap();
        assert_eq!(p.base["pad.1"], Binding::command("edit.undo"));
        assert_eq!((r.mapped.len(), r.dropped.len()), (1, 1), "{r:?}");
    }

    #[test]
    fn rating_keys_are_read_whole() {
        for bad in ["Rate9Stars", "Rate3Banana", "Rate0Stars", "Select7Stars", "Select2Things", "FilterRatingBanana", "FilterRating3x"] {
            assert!(matches!(map_key(bad), Mapped::Dropped(_)), "{bad} -> {:?}", map_key(bad));
        }
        for good in ["Rate1Star", "Rate5Stars", "Select1Star", "FilterRatingNone", "FilterRating2Stars"] {
            assert!(matches!(map_key(good), Mapped::To(..)), "{good}");
        }
    }

    #[test]
    fn a_default_feel_in_the_file_replaces_the_shipped_override() {
        let mut s = SurfaceSettings::default();
        assert!(s.tuning.contains_key("wb.temp"), "shipped with its own feel");
        let r = import_settings(&mut s, r#"{"controls": {"adjustmentProfiles": {"Kelvin": {"speedMultiplier": 1}}}}"#).unwrap();
        assert_eq!(s.tuning_of("wb.temp"), Tuning::default());
        assert_eq!(r.mapped.len(), 1, "{r:?}");
    }

    #[test]
    fn an_on_screen_display_turned_on_shows() {
        let mut s = SurfaceSettings::default();
        s.osd.set_mode(crate::settings::OsdMode::Off);
        import_settings(&mut s, r#"{"osd": {"enabled": true}}"#).unwrap();
        assert_ne!(s.osd.mode, crate::settings::OsdMode::Off);
    }

    #[test]
    fn a_setting_nothing_uses_is_not_reported_as_brought_over() {
        let mut s = SurfaceSettings::default();
        let r = import_settings(&mut s, r#"{"controls": {"enableEchoSuppression": false, "echoSuppressionMs": 150}}"#).unwrap();
        assert!(!s.transport.echo_suppression);
        assert_eq!(r.mapped.len(), 1, "{r:?}");
        assert!(r.dropped.iter().any(|l| l.from.contains("Echo")), "{r:?}");
    }

    #[test]
    fn the_colour_editor_keys_open_the_colour_mixer() {
        // not `section.color`, which folds Basic away when it is open
        assert_eq!(binding_of("DirectColorEditor"), Some(Binding::command("view.colorMixer")));
        assert_eq!(context_of("Direct Color Editor"), Some("develop.mixer"));
        for p in crate::defaults::profiles() {
            for b in p.pages.iter().flat_map(|pg| pg.bindings.values()).chain(p.base.values()) {
                assert_ne!(b, &Binding::command("section.color"), "{}", p.name);
            }
        }
        // keys saved before keep their label and icon
        for command in ["view.colorMixer", "section.color"] {
            let b = Binding::command(command);
            assert_eq!(crate::icons::command_label(command, &Value::Null), "Color", "{command}");
            assert!(crate::icons::icon_for(&b).is_some(), "{command}");
        }
    }
}
