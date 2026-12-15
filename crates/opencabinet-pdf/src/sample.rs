// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Plain sheet sets of our own, for tests and examples: no drawing from
//! anyone else is needed to try Review.

use std::fmt::Write as _;

use lopdf::{Object, Stream, dictionary};

/// A PDF of one blank page `width × height` points.
#[must_use]
pub fn blank(width: f64, height: f64) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width:.2} {height:.2}] /Resources << >> >>"
        ),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(table, "{offset:010} 00000 n ");
    }
    let _ = write!(
        table,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    pdf.extend_from_slice(table.as_bytes());
    pdf
}

/// A PDF of `pages` sheets of `width × height` points, each with a border,
/// a grid of `lines` lines across and as many down, and its sheet number
/// in the corner.
#[must_use]
pub fn sheets(pages: usize, width: f64, height: f64, lines: usize) -> Vec<u8> {
    let mut kids = String::new();
    for i in 0..pages {
        let _ = write!(kids, "{} 0 R ", 4 + 2 * i);
    }
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    for i in 0..pages {
        let mut content = format!(
            "0 0 0 RG 2 w 18 18 {:.2} {:.2} re S 0.5 w\n",
            width - 36.0,
            height - 36.0
        );
        let steps = u32::try_from(lines + 1).unwrap_or(u32::MAX);
        for n in 1..steps {
            let x = 18.0 + (width - 36.0) * f64::from(n) / f64::from(steps);
            let y = 18.0 + (height - 36.0) * f64::from(n) / f64::from(steps);
            let _ = writeln!(content, "{x:.2} 18 m {x:.2} {:.2} l S", height - 18.0);
            let _ = writeln!(content, "18 {y:.2} m {:.2} {y:.2} l S", width - 18.0);
        }
        let _ = writeln!(
            content,
            "BT /F1 14 Tf {:.2} 30 Td (A-{}) Tj ET",
            width - 90.0,
            201 + i
        );
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width:.2} {height:.2}] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content.as_bytes());
        stream.extend_from_slice(b"\nendstream");
        objects.push(stream);
    }
    let mut pdf = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(table, "{offset:010} 00000 n ");
    }
    let _ = write!(
        table,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    pdf.extend_from_slice(table.as_bytes());
    pdf
}

/// A sheet `width × height` points large that shows only a picture, a
/// checker of 2 × 2 grays stretched over it, inside a form, as scanned
/// sheets often are.
#[must_use]
pub fn scanned(width: f64, height: f64) -> Vec<u8> {
    let mut pdf = lopdf::Document::with_version("1.7");
    let pages = pdf.new_object_id();
    let picture = pdf.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![0, 255, 255, 0],
    ));
    let form = pdf.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => numbers(&[0.0, 0.0, 1.0, 1.0]),
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => picture } },
        },
        b"/Im0 Do".to_vec(),
    ));
    let content = pdf.add_object(Stream::new(
        dictionary! {},
        format!("q {width:.2} 0 0 {height:.2} 0 0 cm /Fm0 Do Q").into_bytes(),
    ));
    let page = pdf.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "MediaBox" => numbers(&[0.0, 0.0, width, height]),
        "Resources" => dictionary! { "XObject" => dictionary! { "Fm0" => form } },
    });
    pdf.objects.insert(
        pages,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
        }),
    );
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    pdf.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    // Written in memory: it cannot fail.
    let _ = pdf.save_to(&mut bytes);
    bytes
}

#[expect(clippy::cast_possible_truncation, reason = "PDF reals")]
fn numbers(values: &[f64]) -> Object {
    Object::Array(values.iter().map(|&v| Object::Real(v as f32)).collect())
}

/// A sheet with markups as another program could have made them: a cloud
/// with keys of its own and its own appearance, a pop-up note, a reply to
/// the cloud, a line measured to 1/4" = 1'-0" and a link.
///
/// # Panics
/// Never: it writes only what it builds.
#[must_use]
pub fn foreign_markups() -> Vec<u8> {
    let mut document = lopdf::Document::load_mem(&sheets(1, 2592.0, 1728.0, 4)).unwrap();
    let page = *document.get_pages().get(&1).unwrap();
    let look = document.add_object(lopdf::Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => numbers(&[0.0, 0.0, 10.0, 10.0]),
        },
        b"0 0 1 rg 0 0 10 10 re f".to_vec(),
    ));
    let cloud = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Polygon",
        "Rect" => numbers(&[90.0, 90.0, 310.0, 210.0]),
        "Vertices" => numbers(&[100.0, 100.0, 300.0, 100.0, 300.0, 200.0, 100.0, 200.0]),
        "C" => numbers(&[0.0, 0.0, 1.0]),
        "BE" => dictionary! { "S" => "C", "I" => 2 },
        "Contents" => Object::string_literal("Check"),
        "T" => Object::string_literal("Someone"),
        "Subj" => Object::string_literal("Cloud+"),
        "OtherProgram" => dictionary! { "Column" => Object::string_literal("Phase 2") },
        "AP" => dictionary! { "N" => look },
    });
    let popup = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Parent" => cloud,
        "Rect" => numbers(&[320.0, 100.0, 500.0, 200.0]),
    });
    let reply = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "IRT" => cloud,
        "Rect" => numbers(&[100.0, 100.0, 120.0, 120.0]),
        "Contents" => Object::string_literal("Done"),
    });
    let measured = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Line",
        "Rect" => numbers(&[0.0, 390.0, 220.0, 410.0]),
        "L" => numbers(&[0.0, 400.0, 216.0, 400.0]),
        "IT" => "LineDimension",
        "Measure" => dictionary! {
            "Type" => "Measure",
            "Subtype" => "RL",
            "R" => Object::string_literal("1 in = 4 ft"),
            "X" => vec![Object::Dictionary(dictionary! {
                "Type" => "NumberFormat",
                "U" => Object::string_literal("ft"),
                "C" => Object::Real(1.0 / 18.0),
            })],
        },
    });
    let link = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => numbers(&[0.0, 0.0, 10.0, 10.0]),
    });
    let page = document
        .get_object_mut(page)
        .unwrap()
        .as_dict_mut()
        .unwrap();
    page.set(
        "Annots",
        [cloud, popup, reply, measured, link]
            .into_iter()
            .map(Object::Reference)
            .collect::<Vec<_>>(),
    );
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// Three sheets with bookmarks, each pointing at its page a different way:
/// straight at the page, through an action, and by a name.
///
/// ```text
/// Plans            (no page)
///   A-101 Floor plan       → page 1, straight
///   A-102 Elevación norte  → page 2, through an action
/// Details          → page 3, by name
/// ```
///
/// # Panics
/// Never: it reads and writes only what it builds.
#[must_use]
pub fn bookmarked() -> Vec<u8> {
    let mut document = lopdf::Document::load_mem(&sheets(3, 1224.0, 792.0, 3)).unwrap();
    let pages: Vec<lopdf::ObjectId> = document.get_pages().into_values().collect();
    let outlines = document.new_object_id();
    let plans = document.new_object_id();
    let first = document.new_object_id();
    let second = document.new_object_id();
    let details = document.new_object_id();
    let text = |t: &str| Object::string_literal(crate::text::encode(t));
    let fit = |page: lopdf::ObjectId| Object::Array(vec![page.into(), "Fit".into()]);
    document.objects.insert(
        first,
        dictionary! {
            "Title" => text("A-101 Floor plan"), "Parent" => plans, "Next" => second,
            "Dest" => fit(pages[0]),
        }
        .into(),
    );
    document.objects.insert(
        second,
        dictionary! {
            "Title" => text("A-102 Elevación norte"), "Parent" => plans, "Prev" => first,
            "A" => dictionary! { "S" => "GoTo", "D" => fit(pages[1]) },
        }
        .into(),
    );
    document.objects.insert(
        plans,
        dictionary! {
            "Title" => text("Plans"), "Parent" => outlines, "Next" => details,
            "First" => first, "Last" => second, "Count" => 2,
        }
        .into(),
    );
    document.objects.insert(
        details,
        dictionary! {
            "Title" => text("Details"), "Parent" => outlines, "Prev" => plans,
            "Dest" => Object::string_literal("sheet-3"),
        }
        .into(),
    );
    document.objects.insert(
        outlines,
        dictionary! { "Type" => "Outlines", "First" => plans, "Last" => details, "Count" => 2 }
            .into(),
    );
    let names = document.add_object(dictionary! {
        "Names" => vec![Object::string_literal("sheet-3"), fit(pages[2])],
    });
    let root = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    let catalog = document
        .get_object_mut(root)
        .unwrap()
        .as_dict_mut()
        .unwrap();
    catalog.set("Outlines", outlines);
    catalog.set("Names", dictionary! { "Dests" => names });
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}
