//! One test per control-flow shape: the expected tree in the debug text form, checked by
//! `verify_regions` in every mode.

mod support;

use support::structure_spec;

fn show(name: &str, spec: &str) {
    let s = structure_spec(spec);
    println!("--- {name}\n{}{:?}\n", s.text, s.metrics);
}

#[test]
fn explore() {
    show("if", "b0: S; if b1 b2\nb1: S; jump b2\nb2: ret");
    show("if-else", "b0: if b1 b2\nb1: S; jump b3\nb2: S; jump b3\nb3: ret");
    show(
        "else-if",
        "b0: if b1 b2\nb1: S; jump b6\nb2: S; if b3 b4\nb3: S; jump b6\nb4: S; if b5 b6\nb5: S; jump b6\nb6: ret",
    );
    show("and", "b0: if b1 b3\nb1: if b2 b3\nb2: S; jump b3\nb3: ret");
    show("or", "b0: if b2 b1\nb1: if b2 b3\nb2: S; jump b3\nb3: ret");
    show("and-else", "b0: if b1 b3\nb1: if b2 b3\nb2: S; jump b4\nb3: S; jump b4\nb4: ret");
    show("impure-and-else", "b0: if b1 b3\nb1: S; if b2 b3\nb2: S; jump b4\nb3: S; jump b4\nb4: ret");
    show("early-return", "b0: if b1 b2\nb1: ret\nb2: S; if b3 b4\nb3: ret\nb4: S; jump b5\nb5: ret");
    show("while", "b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret");
    show("do-while", "b0: S; jump b1\nb1: S; jump b2\nb2: S; if b1 b3\nb3: ret");
    show(
        "for-continue",
        "b0: S; jump b1\nb1: if b2 b6\nb2: S; if b5 b3\nb3: S; if b5 b4\nb4: S; jump b5\nb5: S; jump b1\nb6: ret",
    );
    show(
        "break-continue",
        "b0: jump b1\nb1: if b2 b6\nb2: S; if b1 b3\nb3: S; if b6 b4\nb4: S; jump b1\nb6: S; ret",
    );
    show(
        "nested-break2",
        "b0: jump b1\nb1: S; if b2 b6\nb2: S; if b3 b5\nb3: S; if b6 b4\nb4: S; jump b2\nb5: S; jump b1\nb6: ret",
    );
    show(
        "two-latches",
        "b0: jump b1\nb1: S; if b2 b5\nb2: S; if b1 b3\nb3: S; if b1 b4\nb4: S; jump b5\nb5: ret",
    );
    show("infinite", "b0: jump b1\nb1: S; jump b2\nb2: S; jump b1");
    show("self-loop", "b0: jump b1\nb1: S; if b1 b2\nb2: ret");
    show("entry-loop", "b0: S; if b0 b1\nb1: ret");
    show(
        "switch",
        "b0: switch 0:b1 1:b2 2:b3 default:b4\nb1: S; jump b5\nb2: S; jump b5\nb3: S; jump b5\nb4: S; jump b5\nb5: ret",
    );
    show("switch-fall", "b0: switch 0:b1 1:b2 2:b2 default:b4\nb1: S; jump b2\nb2: S; jump b4\nb4: ret");
    show("switch-returns", "b0: switch 0:b1 1:b2 default:b3\nb1: ret\nb2: ret\nb3: S; jump b4\nb4: S; ret");
    show(
        "switch-in-loop",
        "b0: jump b1\nb1: S; switch 0:b2 1:b3 2:b6 default:b4\nb2: S; jump b1\nb3: S; jump b4\nb4: S; if b1 b5\nb5: S; jump b6\nb6: ret",
    );
    show("irreducible", "b0: if b1 b2\nb1: S; jump b2\nb2: S; if b1 b3\nb3: ret");
    show("unreachable", "b0: ret\nb1: S; jump b2\nb2: if b1 b0");
    show(
        "goto-fail",
        "b0: S; if b5 b1\nb1: S; if b5 b2\nb2: S; if b3 b4\nb3: S; jump b4\nb4: S; ret\nb5: S; ret",
    );
}
