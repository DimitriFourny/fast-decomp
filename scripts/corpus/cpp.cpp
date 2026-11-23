#include <map>
#include <string>
#include <vector>
#include <memory>
#include <stdexcept>
#include <algorithm>
#include <cstdio>
struct Shape { virtual ~Shape() {} virtual double area() const = 0; virtual const char *name() const { return "shape"; } };
struct Rect : Shape { double w, h; Rect(double w, double h) : w(w), h(h) {} double area() const override { return w * h; } const char *name() const override { return "rect"; } };
struct Circle : Shape { double r; explicit Circle(double r) : r(r) {} double area() const override { return 3.141592653589793 * r * r; } };
__attribute__((noinline)) double total_area(const std::vector<std::unique_ptr<Shape>> &v) { double s = 0; for (auto &p : v) s += p->area(); return s; }
__attribute__((noinline)) int count_words(const std::string &text, std::map<std::string, int> &out) { size_t i = 0; int n = 0; while (i < text.size()) { while (i < text.size() && text[i] == ' ') i++; size_t j = i; while (j < text.size() && text[j] != ' ') j++; if (j > i) { out[text.substr(i, j - i)]++; n++; } i = j; } return n; }
__attribute__((noinline)) int parse_positive(const std::string &s) { int v = std::stoi(s); if (v <= 0) throw std::invalid_argument("not positive: " + s); return v; }
__attribute__((noinline)) int safe_parse(const std::string &s) { try { return parse_positive(s); } catch (const std::exception &e) { std::fprintf(stderr, "%s\n", e.what()); return -1; } }
template <typename T> __attribute__((noinline)) T clamp_sum(const std::vector<T> &v, T lo, T hi) { T s{}; for (auto x : v) s += std::min(std::max(x, lo), hi); return s; }
int main(int argc, char **argv) {
  std::vector<std::unique_ptr<Shape>> shapes; shapes.push_back(std::make_unique<Rect>(2, 3)); shapes.push_back(std::make_unique<Circle>(argc));
  std::map<std::string, int> words; std::string text; for (int i = 1; i < argc; i++) { text += argv[i]; text += ' '; }
  int n = count_words(text, words); std::vector<int> iv{1, 5, 9, argc}; std::vector<double> dv{0.5, 2.5, double(argc)};
  std::sort(iv.begin(), iv.end(), [](int a, int b) { return a > b; });
  std::printf("%f %d %zu %d %d %f %s\n", total_area(shapes), n, words.size(), safe_parse(argc > 1 ? argv[1] : "7"), clamp_sum(iv, 2, 6), clamp_sum(dv, 1.0, 2.0), shapes[0]->name());
  return 0;
}
