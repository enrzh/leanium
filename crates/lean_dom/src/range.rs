/// Snap a bounded control value to its step, with ties towards positive infinity.
/// Match the 15 significant digits used by the HTML input bindings.
pub fn fit_step(value: f64, least: f64, most: f64, base: f64, step: f64) -> f64 {
    let rounded = |n: f64| format!("{n:.14e}").parse::<f64>().unwrap_or(n);
    let value = value.max(least).min(most);
    if step == 0.0 {
        return value;
    }
    let steps = rounded((value - base) / step);
    let nearest = if steps - steps.floor() >= 0.5 {
        steps.ceil()
    } else {
        steps.floor()
    };
    let mut near = rounded(base + nearest * step);
    if near > most {
        near = rounded(near - step);
    }
    if near < least {
        near = rounded(near + step);
    }
    // Not if there is no step within the limits, nor for sizes that no number has.
    if (least..=most).contains(&near) {
        near
    } else {
        value
    }
}
