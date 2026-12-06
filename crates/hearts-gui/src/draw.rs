//! Low-level painting: rotated card sprites, shadows, outlines, felt and labels.

use crate::layout::Placed;
use eframe::egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId, Vec2,
    epaint::Vertex, pos2, vec2,
};

pub const FELT_DARK: Color32 = Color32::from_rgb(9, 58, 30);
pub const GOLD: Color32 = Color32::from_rgb(255, 205, 70);
pub const HINT: Color32 = Color32::from_rgb(90, 220, 255);

/// The four corners of a rotated rectangle, clockwise from top-left.
pub fn corners(p: &Placed, grow: f32) -> [Pos2; 4] {
    let (s, c) = p.angle.sin_cos();
    let h = (p.size + Vec2::splat(grow * 2.0)) * 0.5;
    let rot = |x: f32, y: f32| p.center + vec2(x * c - y * s, x * s + y * c);
    [
        rot(-h.x, -h.y),
        rot(h.x, -h.y),
        rot(h.x, h.y),
        rot(-h.x, h.y),
    ]
}

fn quad(mesh: &mut Mesh, pts: [Pos2; 4], uv: [Pos2; 4], color: Color32) {
    let base = mesh.vertices.len() as u32;
    for (pos, uv) in pts.into_iter().zip(uv) {
        mesh.vertices.push(Vertex { pos, uv, color });
    }
    mesh.add_triangle(base, base + 1, base + 2);
    mesh.add_triangle(base, base + 2, base + 3);
}

/// A soft drop shadow under a card.
pub fn shadow(painter: &Painter, p: &Placed, strength: f32) {
    let mut shifted = *p;
    shifted.center += vec2(2.0, 3.5) * (p.size.y / 150.0).max(0.5);
    for (grow, alpha) in [(3.0, 0.10), (1.5, 0.14), (0.0, 0.18)] {
        let a = (alpha * strength * 255.0) as u8;
        painter.add(Shape::convex_polygon(
            corners(&shifted, grow).to_vec(),
            Color32::from_black_alpha(a),
            Stroke::NONE,
        ));
    }
}

/// Draws a textured card at a placement, multiplied by `tint`.
pub fn card(painter: &Painter, texture: TextureId, p: &Placed, tint: Color32) {
    let mut mesh = Mesh::with_texture(texture);
    quad(
        &mut mesh,
        corners(p, 0.0),
        [
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
        ],
        tint,
    );
    painter.add(Shape::mesh(mesh));
}

/// An outline around a placed card.
pub fn outline(painter: &Painter, p: &Placed, grow: f32, stroke: Stroke) {
    painter.add(Shape::closed_line(corners(p, grow).to_vec(), stroke));
}

/// A glow made of a few widening translucent outlines.
pub fn glow(painter: &Painter, p: &Placed, color: Color32, intensity: f32) {
    for (i, w) in [6.0f32, 4.0, 2.0].into_iter().enumerate() {
        let a = (intensity * (0.18 + 0.2 * i as f32)).clamp(0.0, 1.0);
        outline(painter, p, w * 0.8, Stroke::new(w, color.gamma_multiply(a)));
    }
}

/// The felt: a radial gradient from a lighter centre to dark edges, plus a rail line.
pub fn felt(painter: &Painter, rect: Rect) {
    painter.rect_filled(rect, 0.0, FELT_DARK);
    let mut mesh = Mesh::default();
    let c = rect.center();
    let rx = rect.width() * 0.62;
    let ry = rect.height() * 0.62;
    let center_color = Color32::from_rgb(34, 135, 72);
    mesh.colored_vertex(c, center_color);
    let n = 64;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        mesh.colored_vertex(c + vec2(a.cos() * rx, a.sin() * ry), FELT_DARK);
    }
    for i in 0..n {
        mesh.add_triangle(0, i + 1, i + 2);
    }
    painter.add(Shape::mesh(mesh));
    let inner = rect.shrink2(vec2(rect.width() * 0.035, rect.height() * 0.04));
    painter.rect_stroke(
        inner,
        (inner.height() * 0.5).min(160.0),
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 18)),
        StrokeKind::Inside,
    );
}

/// A text label on a rounded translucent pill. Returns the pill rect.
pub fn pill(
    painter: &Painter,
    at: Pos2,
    align: Align2,
    text: &str,
    size: f32,
    fg: Color32,
    bg: Color32,
) -> Rect {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), fg);
    let pad = vec2(size * 0.7, size * 0.35);
    let rect = align.anchor_size(at, galley.size() + pad * 2.0);
    painter.rect_filled(rect, rect.height() * 0.5, bg);
    painter.galley(rect.min + pad, galley, fg);
    rect
}

/// A filled arrow from `from` to `to`.
pub fn arrow(painter: &Painter, from: Pos2, to: Pos2, width: f32, color: Color32) {
    let dir = (to - from).normalized();
    let normal = vec2(-dir.y, dir.x);
    let head = width * 2.6;
    let neck = to - dir * head;
    painter.line_segment([from, neck], Stroke::new(width, color));
    painter.add(Shape::convex_polygon(
        vec![to, neck + normal * width * 1.6, neck - normal * width * 1.6],
        color,
        Stroke::NONE,
    ));
}

/// A crescent moon lit on the left: the lune between the left half of a circle and a
/// half-ellipse with horizontal radius `k * radius` (0 < k < 1).
pub fn crescent(painter: &Painter, center: Pos2, radius: f32, k: f32, color: Color32) {
    let mut mesh = Mesh::default();
    let n = 48;
    for i in 0..=n {
        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / n as f32;
        let (s, c) = a.sin_cos();
        mesh.colored_vertex(center + vec2(c * radius, s * radius), color);
        mesh.colored_vertex(center + vec2(c * radius * k, s * radius), color);
    }
    for i in 0..n as u32 {
        let b = i * 2;
        mesh.add_triangle(b, b + 1, b + 2);
        mesh.add_triangle(b + 1, b + 3, b + 2);
    }
    painter.add(Shape::mesh(mesh));
}

/// A five-pointed star.
pub fn star(painter: &Painter, center: Pos2, radius: f32, angle: f32, color: Color32) {
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let r = if i % 2 == 0 { radius } else { radius * 0.45 };
        let a = angle + i as f32 * std::f32::consts::PI / 5.0 - std::f32::consts::FRAC_PI_2;
        pts.push(center + vec2(a.cos() * r, a.sin() * r));
    }
    // Draw as triangles from the centre (the star is not convex).
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for p in &pts {
        mesh.colored_vertex(*p, color);
    }
    for i in 0..10u32 {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
    }
    painter.add(Shape::mesh(mesh));
}
