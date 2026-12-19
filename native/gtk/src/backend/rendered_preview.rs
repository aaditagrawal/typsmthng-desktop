//! Immutable page sources shared by the editor, presenter, and audience.
use std::sync::{Arc, LazyLock};

use sha2::{Digest, Sha256};

use super::{preview::SourceMap, SvgPage};

#[derive(Clone)]
pub enum PageSource {
    Svg(Arc<[u8]>),
    Typst(typst_layout::Page),
}

pub struct PreparedPage {
    pub source: PageSource,
    pub fingerprint: [u8; 32],
    pub dimensions: Option<(f64, f64)>,
}

impl PreparedPage {
    fn new(svg: String, dimensions: Option<(f64, f64)>, page: Option<typst_layout::Page>) -> Self {
        // SVG identity ignores source-only edits that change Typst's spans.
        let fingerprint = Sha256::digest(svg.as_bytes()).into();
        let source = match page {
            Some(page) => PageSource::Typst(page),
            None => PageSource::Svg(Arc::from(svg.into_bytes())),
        };
        Self {
            source,
            fingerprint,
            dimensions,
        }
    }
}

#[derive(Default)]
pub struct PreparedPreview {
    pub pages: Vec<PreparedPage>,
    pub rendered_notes: Vec<Option<PreparedPage>>,
}

pub fn prepare_preview(
    pages: Vec<SvgPage>,
    map: Option<&SourceMap>,
    notes_layout: &str,
) -> PreparedPreview {
    let split = match notes_layout {
        "right-half" => true,
        "whole" => false,
        _ => pages.iter().all(|page| {
            page.width_points
                .zip(page.height_points)
                .is_some_and(|(w, h)| h > 0.0 && w / h >= 2.6)
        }),
    };
    let mut preview = PreparedPreview::default();
    for (index, page) in pages.into_iter().enumerate() {
        let size = page
            .width_points
            .zip(page.height_points)
            .filter(|(w, h)| w.is_finite() && h.is_finite() && *w > 0.0 && *h > 0.0);
        if let Some((width, height)) = size.filter(|_| split) {
            // Crops must keep the full page coordinate system, including gradients.
            let half = width / 2.0;
            let crop = |x| {
                PreparedPage::new(
                    crop_svg(&page.svg, x, half, height),
                    Some((half, height)),
                    None,
                )
            };
            preview.pages.push(crop(0.0));
            preview.rendered_notes.push(Some(crop(half)));
        } else {
            preview.pages.push(PreparedPage::new(
                page.svg,
                size,
                map.and_then(|map| map.page(index)),
            ));
            preview.rendered_notes.push(None);
        }
    }
    preview
}

fn crop_svg(svg: &str, x: f64, width: f64, height: f64) -> String {
    static VIEW_BOX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"\bviewBox="[^"]*""#).unwrap());
    static WIDTH: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"\bwidth="[0-9.]+(?:pt)?""#).unwrap());
    let svg = VIEW_BOX.replacen(
        svg,
        1,
        format!("viewBox=\"{x:.3} 0 {width:.3} {height:.3}\""),
    );
    WIDTH
        .replacen(&svg, 1, format!("width=\"{width:.3}pt\""))
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: f64, height: f64) -> SvgPage {
        SvgPage {
            page: 1,
            svg: format!(
                r#"<svg width="{width}pt" height="{height}pt" viewBox="0 0 {width} {height}"><text>slide</text></svg>"#
            ),
            width_points: Some(width),
            height_points: Some(height),
        }
    }

    fn svg(page: &PreparedPage) -> &str {
        let PageSource::Svg(bytes) = &page.source else {
            panic!("expected SVG")
        };
        std::str::from_utf8(bytes).unwrap()
    }

    #[test]
    fn prepared_preview_splits_ultrawide_notes() {
        let preview = prepare_preview(vec![page(1200.0, 400.0)], None, "auto");
        let slide = &preview.pages[0];
        let notes = preview.rendered_notes[0].as_ref().unwrap();
        assert!(svg(slide).contains(r#"viewBox="0.000 0 600.000 400.000""#));
        assert!(svg(notes).contains(r#"viewBox="600.000 0 600.000 400.000""#));
        assert_ne!(slide.fingerprint, notes.fingerprint);
        assert_eq!(slide.dimensions, Some((600.0, 400.0)));
    }

    #[test]
    fn prepared_preview_respects_mixed_pages_and_layout_overrides() {
        for (layout, pages, split) in [
            ("auto", vec![page(1200.0, 400.0), page(600.0, 800.0)], false),
            ("whole", vec![page(1200.0, 400.0)], false),
            ("right-half", vec![page(1200.0, 800.0)], true),
        ] {
            let count = pages.len();
            let preview = prepare_preview(pages, None, layout);
            assert_eq!(preview.pages.len(), count);
            assert_eq!(preview.rendered_notes.len(), count);
            assert!(preview
                .rendered_notes
                .iter()
                .all(|note| note.is_some() == split));
        }
    }

    #[test]
    fn forced_notes_split_preserves_pages_without_valid_dimensions() {
        for dimensions in [
            (None, Some(400.0)),
            (Some(1200.0), None),
            (Some(0.0), Some(400.0)),
            (Some(f64::NAN), Some(400.0)),
        ] {
            let mut page = page(1200.0, 400.0);
            (page.width_points, page.height_points) = dimensions;
            let original = page.svg.clone();
            let preview = prepare_preview(vec![page], None, "right-half");
            assert_eq!(svg(&preview.pages[0]), original);
            assert!(preview.rendered_notes[0].is_none());
        }
    }
}
