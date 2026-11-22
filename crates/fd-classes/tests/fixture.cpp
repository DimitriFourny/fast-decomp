// The class model's fixture (crates/fd-classes/tests/compiled.rs): single inheritance with
// overrides, an abstract base, multiple inheritance with thunks, virtual inheritance (VTTs and
// construction vtables), templates, and (with second_tu.cpp) two classes of one name in
// anonymous namespaces. Built with and without -fno-rtti and -s; never run.
#include <cstdio>
#include <cstdlib>
struct Base { int b; Base(); virtual ~Base(); virtual int f(); virtual int g(); };
__attribute__((noinline)) Base::Base() : b(1) {}
Base::~Base() { std::puts("~Base"); }
int Base::f() { return b * 3 + 1; }
int Base::g() { return b * 7 + 2; }
struct Mid : Base { int m; Mid(); ~Mid() override; int f() override; virtual int h(); };
__attribute__((noinline)) Mid::Mid() : m(3) { std::puts("Mid"); }
Mid::~Mid() { std::puts("~Mid"); }
int Mid::f() { return m * 5 + 3; }
int Mid::h() { return m * 11 + 5; }
struct Leaf : Mid { int l; Leaf(); ~Leaf() override; int h() override; virtual int k(); };
__attribute__((noinline)) Leaf::Leaf() : l(4) { std::puts("Leaf"); }
Leaf::~Leaf() { std::puts("~Leaf"); }
int Leaf::h() { return l * 13 + 7; }
int Leaf::k() { return l * 17 + 8; }
struct Abstract { virtual ~Abstract() {} virtual int pure() = 0; virtual int q() { return 9; } };
struct Impl : Abstract { int pure() override { return 10; } };
struct I1 { int x1; virtual ~I1() {} virtual int a1() { return x1 + 11; } };
struct I2 { int x2; virtual ~I2() {} virtual int a2() { return x2 + 12; } };
struct Multi : I1, I2 { int a1() override { return x1 * 13; } int a2() override { return x2 * 14; } virtual int own() { return 15; } };
struct VB { int v; virtual ~VB() {} virtual int vf() { return 16; } };
struct VL : virtual VB { virtual int l() { return 17; } };
struct VR : virtual VB { virtual int r() { return 18; } };
struct Diamond : VL, VR { int vf() override { return 19; } };
template <class T> struct Box { T t; virtual ~Box() {} virtual T get() { return t; } };
namespace { struct Same { virtual ~Same() { std::puts("same 1"); } virtual int s() { return 20; } }; }
void *make_other_same();
__attribute__((noinline)) Base *mk(int i) {
  switch (i) {
  case 0: return new Base; case 1: return new Mid; default: return new Leaf; }
}
__attribute__((noinline)) void *make_same() { return new Same; }
int main(int argc, char **argv) {
  Base *b = mk(argc); int s = b->f() + b->g(); delete b;
  Abstract *a = new Impl; s += a->pure() + a->q(); delete a;
  Multi *m = new Multi; I2 *i2 = m; s += i2->a2() + m->own(); delete i2;
  Diamond *d = new Diamond; VB *vb = d; s += vb->vf(); delete d;
  Box<int> *bi = new Box<int>; bi->t = argc; Box<double> *bd = new Box<double>; bd->t = argc;
  s += bi->get() + (int)bd->get(); delete bi; delete bd;
  s += static_cast<Same *>(argc > 5 ? make_other_same() : make_same())->s();
  std::printf("%d\n", s);
}
