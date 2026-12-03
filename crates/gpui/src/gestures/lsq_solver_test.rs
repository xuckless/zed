// Ported from flutter/flutter packages/flutter/test/gestures/lsq_solver_test.dart @ 3.50.1 (ae9b586f34a8443573f82ef57c3bf914a908cbf7).
// Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.

use super::lsq_solver::LeastSquaresSolver;

fn approx(value: f64, expectation: f64) -> bool {
    const EPS: f64 = 1e-6;
    (value - expectation).abs() < EPS
}

const X: [f64; 9] = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
const W: [f64; 9] = [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
const LINE: [f64; 9] = [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
const SLOPED_LINE: [f64; 9] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];

/// Fits of `y` over `X` (weights `W`) at a degree: the expected coefficients and confidence.
/// To add one: a row with the Flutter test's name, `y`, the degree and the expected fit.
const FITS: &[(&str, &[f64], usize, &[f64], f64)] = &[
    (
        "Least-squares fit: linear polynomial to line",
        &LINE,
        1,
        &[1.0, 0.0],
        1.0,
    ),
    (
        "Least-squares fit: linear polynomial to sloped line",
        &SLOPED_LINE,
        1,
        &[1.0, 1.0],
        1.0,
    ),
    (
        "Least-squares fit: quadratic polynomial to line",
        &LINE,
        2,
        &[1.0, 0.0, 0.0],
        1.0,
    ),
    (
        "Least-squares fit: quadratic polynomial to sloped line",
        &SLOPED_LINE,
        2,
        &[1.0, 1.0, 0.0],
        1.0,
    ),
];

#[test]
fn least_squares_fits() {
    for (name, y, degree, coefficients, confidence) in FITS {
        let solver = LeastSquaresSolver { x: &X, y, w: &W };
        let fit = solver.solve(*degree).expect(name);

        assert_eq!(fit.coefficients.len(), coefficients.len(), "{name}");
        for (actual, expected) in fit.coefficients.iter().zip(*coefficients) {
            assert!(approx(*actual, *expected), "{name}: {:?}", fit.coefficients);
        }
        assert!(
            approx(fit.confidence, *confidence),
            "{name}: confidence {}",
            fit.confidence
        );
    }
}

#[test]
fn least_squares_rejects_degenerate_inputs() {
    let cases: [(&str, &[f64], &[f64], &[f64], usize); 8] = [
        ("mismatched x and y", &[0.0, 1.0], &[0.0], &[1.0, 1.0], 1),
        ("mismatched w", &[0.0, 1.0], &[0.0, 1.0], &[1.0], 1),
        ("nan in x", &[0.0, f64::NAN, 2.0], &[0.0, 1.0, 2.0], &[1.0; 3], 1),
        ("nan in y", &[0.0, 1.0, 2.0], &[0.0, f64::NAN, 2.0], &[1.0; 3], 1),
        ("inf in w", &[0.0, 1.0, 2.0], &[0.0, 1.0, 2.0], &[1.0, f64::INFINITY, 1.0], 1),
        ("identical x (singular)", &[1.0, 1.0, 1.0], &[0.0, 1.0, 2.0], &[1.0; 3], 1),
        ("zero weights", &[0.0, 1.0, 2.0], &[0.0, 1.0, 2.0], &[0.0; 3], 1),
        ("overflowing x^2", &[0.0, 1e200, 2e200], &[0.0, 1.0, 2.0], &[1.0; 3], 2),
    ];
    for (name, x, y, w, degree) in cases {
        assert!(
            LeastSquaresSolver { x, y, w }.solve(degree).is_none(),
            "{name}"
        );
    }
}
