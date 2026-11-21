mod support;

use support::emit;

#[test]
fn counter_loop() {
    let text = emit(
        "func @0x1000 isa=test form=ssa {
         b0:
           v0:64 = entryreg r1
           v1:64 = const 0
           jump b1(v1)
         b1(v2:64):
           v3:64 = const 1
           v4:64 = add v2, v3
           v5:1 = ult v4, v0
           branch v5, b1(v4), b2
         b2:
           return [r0=v4]
         }",
    );
    println!("{text}");
    panic!();
}
