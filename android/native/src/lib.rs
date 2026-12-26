#[allow(dead_code)]
#[path = "../../../src/pdf_engine.rs"]
mod engine;
use anyhow::{bail, ensure, Context, Result};
use engine::*;
use jni::{
    objects::{JClass, JString},
    sys::jstring,
    JNIEnv,
};
use std::{fs, path::PathBuf};

type Request = (String, PathBuf, Vec<PathBuf>, Vec<String>);

fn process((tool, out, files, args): Request) -> Result<()> {
    let input = files.first().context("Choose an input")?;
    let second = || files.get(1).context("Choose a second file");
    let s = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let n = |i, lo: u32, hi: u32| -> Result<u32> {
        let v = s(i).trim().parse::<u32>().context("Enter a whole number")?;
        ensure!(
            (lo..=hi).contains(&v),
            "Value must be between {lo} and {hi}"
        );
        Ok(v)
    };
    let preset = |i| match s(i) {
        "Letter" => PageSizePreset::Letter,
        "Original" => PageSizePreset::FitToImage,
        _ => PageSizePreset::A4,
    };
    match tool.as_str() {
        "organize" => {
            let mut order = Vec::new();
            for entry in s(0).split(',') {
                let (p, a) = entry.trim().split_once(':').unwrap_or((entry.trim(), "0"));
                let rotation_delta = a.parse::<i32>().context("Invalid rotation")?;
                ensure!(
                    matches!(rotation_delta, 0 | 90 | 180 | 270),
                    "Use 0, 90, 180 or 270 degrees"
                );
                order.push(PageTransform {
                    original_page: p
                        .parse()
                        .context("Enter page numbers separated by commas")?,
                    rotation_delta,
                });
            }
            transform_pages(input, &out, &order)?;
        }
        "merge" => {
            ensure!(files.len() > 1, "Select at least two PDFs");
            let ranges: Vec<_> = s(0).split(';').collect();
            ensure!(ranges.len() <= files.len(), "More ranges than input files");
            let inputs: Vec<_> = files
                .iter()
                .enumerate()
                .map(|(i, p)| (p.clone(), ranges.get(i).unwrap_or(&"").trim().to_owned()))
                .collect();
            merge_pdfs_with_ranges_cancellable(&inputs, &out, None)?;
        }
        "split" => {
            let mode = match s(0) {
                "Bookmarks" => SplitMode::ByBookmarks,
                "Kilobytes" => SplitMode::BySizeKb(n(1, 1, 1000000)? as u64),
                _ => SplitMode::EveryN(n(1, 1, 1000000)?),
            };
            split_pdf_advanced_cancellable(input, mode, &out, None)?;
        }
        "extract" => {
            split_pdf(input, s(0), false, &out)?;
        }
        "remove" => {
            ensure!(!s(0).trim().is_empty(), "Select pages to remove");
            remove_pages(input, &out, s(0))?;
        }
        "sort" => {
            sort_pages_mode(
                input,
                &out,
                match s(0) {
                    "Odd first" => SortMode::OddFirst,
                    "Even first" => SortMode::EvenFirst,
                    _ => SortMode::Reverse,
                },
            )?;
        }
        "rotate" => {
            rotate_pages_bulk(input, &out, s(0), n(1, 90, 270)? as i32)?;
        }
        "sheet" => {
            pages_per_sheet(input, &out, n(0, 2, 4)? as u8)?;
        }
        "images" => {
            images_to_pdf(&files, &out, preset(0), n(1, 0, 200)? as f32)?;
        }
        "embedded" => {
            ensure!(
                extract_images_from_pdf(input, &out)? > 0,
                "No supported embedded images found"
            );
        }
        "text" => {
            pdf_to_text_cancellable(input, &out, None)?;
        }
        "watermark" => {
            ensure!(
                !s(0).trim().is_empty() || files.len() > 1,
                "Enter watermark text"
            );
            let position = match s(5) {
                "Tile" => WatermarkPosition::Tile,
                "Top left" => WatermarkPosition::TopLeft,
                "Top right" => WatermarkPosition::TopRight,
                "Bottom left" => WatermarkPosition::BottomLeft,
                "Bottom right" => WatermarkPosition::BottomRight,
                _ => WatermarkPosition::Center,
            };
            let color =
                u32::from_str_radix(s(6).trim_start_matches('#'), 16).context("Use a hex color")?;
            let channel = |shift: u32| ((color >> shift) & 255) as f32 / 255.;
            let cfg = WatermarkConfig {
                text: s(0).into(),
                page_range: s(1).into(),
                opacity: n(2, 1, 100)? as f32 / 100.,
                angle_deg: n(3, 0, 360)? as f32,
                font_size: n(4, 4, 300)? as f32,
                position,
                image_path: files.get(1).cloned(),
                color_rgb: [channel(16), channel(8), channel(0)],
                ..Default::default()
            };
            add_watermark_advanced_cancellable(input, &out, &cfg, None)?;
        }
        "numbers" => {
            use PageNumberPosition::*;
            let position = match s(1) {
                "Bottom left" => BottomLeft,
                "Bottom right" => BottomRight,
                "Top left" => TopLeft,
                "Top right" => TopRight,
                "Top center" => TopCenter,
                _ => BottomCenter,
            };
            let format = match s(2) {
                "Page 1" => PageNumberFormat::PageN,
                "1 of N" => PageNumberFormat::OfTotal,
                _ => PageNumberFormat::NumberOnly,
            };
            let opts = PageNumberOptions {
                page_range: s(0).into(),
                position,
                format,
                start_number: n(3, 0, 1000000)?,
                font_size: n(4, 4, 200)? as f32,
                margin_pt: n(5, 0, 300)? as f32,
            };
            add_page_numbers_advanced_cancellable(input, &out, &opts, None)?;
        }
        "overlay" => {
            overlay_pdf(input, second()?, &out)?;
        }
        "sign" => {
            sign_pdf(
                input,
                second()?,
                &out,
                n(0, 1, 1000000)?,
                n(1, 0, 100)? as f32 / 100.,
                n(2, 0, 100)? as f32 / 100.,
                n(3, 1, 2000)? as f32,
            )?;
        }
        "protect" => {
            ensure!(!s(0).is_empty(), "Enter an open password");
            ensure!(
                s(0).len() <= 127 && s(1).len() <= 127,
                "Passwords must fit in 127 UTF-8 bytes"
            );
            let perms = PdfPermissions {
                allow_print: s(2) == "Allow",
                allow_copy: s(3) == "Allow",
                allow_edit: s(4) == "Allow",
            };
            if !perms.allow_print || !perms.allow_copy || !perms.allow_edit {
                ensure!(
                    !s(1).is_empty() && s(1) != s(0),
                    "Set a distinct owner password for restrictions"
                );
            }
            protect_pdf_aes256_cancellable(input, &out, s(0), s(1), perms, None)?;
        }
        "unlock" => unlock_pdf(input, &out, s(0))?,
        "flatten" => {
            flatten_pdf(input, &out)?;
        }
        "clean" => remove_metadata(input, &out)?,
        "compress" => {
            let dimension = n(1, 0, 16000)?;
            let target = n(2, 0, 1000000)?;
            compress_pdf_advanced_cancellable(
                input,
                &out,
                n(0, 1, 100)? as u8,
                (dimension > 0).then_some(dimension),
                (target > 0).then_some(target as u64),
                s(3) == "Remove",
                None,
            )?;
        }
        "web" => {
            web_optimize_pdf(input, &out)?;
        }
        "crop" => {
            crop_pdf(
                input,
                &out,
                n(0, 0, 10000)? as f32,
                n(1, 0, 10000)? as f32,
                n(2, 0, 10000)? as f32,
                n(3, 0, 10000)? as f32,
            )?;
        }
        "repair" => {
            repair_pdf(input, &out)?;
        }
        "compare" => {
            let r = compare_pdfs(input, second()?)?;
            let details = if r.differences.is_empty() {
                "No stream differences detected".into()
            } else {
                r.differences.join("\n")
            };
            fs::write(out,format!("First PDF     {} pages, {} bytes, PDF {}\nSecond PDF    {} pages, {} bytes, PDF {}\n\n{}",r.pages_a,r.size_a,r.version_a,r.pages_b,r.size_b,r.version_b,details))?;
        }
        "metadata" => edit_metadata(
            input,
            &out,
            &PdfMetadata {
                title: s(0).into(),
                author: s(1).into(),
                subject: s(2).into(),
                keywords: s(3).into(),
                creator: s(4).into(),
                producer: s(5).into(),
            },
        )?,
        "bookmarks" => {
            let mut list = Vec::new();
            for line in s(0).lines().filter(|x| !x.trim().is_empty()) {
                let (page, title) = line
                    .split_once(' ')
                    .context("Each line needs a page number and title")?;
                ensure!(!title.trim().is_empty(), "Missing bookmark title");
                list.push((
                    title.trim().to_owned(),
                    page.parse().context("Invalid bookmark page")?,
                ));
            }
            ensure!(!list.is_empty(), "Enter at least one bookmark");
            edit_bookmarks(input, &out, &list)?;
        }
        "resize" => {
            resize_pdf_pages(input, &out, preset(0))?;
        }
        _ => bail!("Unknown tool"),
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_dev_rustpdf_Engine_run(
    mut env: JNIEnv,
    _class: JClass,
    json: JString,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        let data: String = env.get_string(&json)?.into();
        process(serde_json::from_str(&data)?)
    }));
    let message = match result {
        Ok(Ok(())) => String::new(),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "Could not process this document".to_owned(),
    };
    env.new_string(message)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}
