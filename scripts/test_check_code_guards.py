import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("guards", Path(__file__).with_name("check-code-guards.py"))
guards = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guards)

ROUTER = "Router::new().route(\"/a\", get(show).post(save))"


def found(code, name="crates/x/src/a.rs"):
    return [text for _, text in guards.problems(name, guards.product_code(code))]


class GuardTests(unittest.TestCase):
    def test_whole_bodies_are_refused_also_across_lines_and_with_a_type(self):
        for code in ("r.text().await", "r\n  .json::<Vec<A>>()\n  .await", "r.bytes().await?"):
            self.assertEqual(len(found(code)), 1, code)
        self.assertEqual(found("name.bytes().all(ok); r.chunk().await; builder.json(&body)"), [])

    def test_git_starts_only_in_wrappers_and_once(self):
        start = 'Command::new("git")'
        wrapper = "crates/eval/src/infrastructure/git.rs"
        self.assertEqual(len(found(start)), 1)
        self.assertEqual(found("Command::new(GIT)", wrapper), [])
        self.assertEqual(len(found(f"{start};\n{start}", wrapper)), 1)
        self.assertEqual(found('Command::new("sleep")'), [])

    def test_write_routes_need_a_limit_and_a_guard(self):
        self.assertEqual(len(found(ROUTER)), 2)
        limited = ROUTER + ".route_layer(DefaultBodyLimit::max(9))"
        self.assertEqual(len(found(limited)), 1)
        self.assertEqual(found(limited + ".route_layer(from_fn_with_state(s, g))"), [])
        self.assertEqual(found('Router::new().route("/a", get(show))'), [])

    def test_inline_tests_are_ignored_but_code_before_them_is_not(self):
        tests = "#[cfg(test)]\nmod tests {\n    r.text().await\n}\n"
        self.assertEqual(found(tests), [])
        self.assertEqual(len(found("r.text().await;\n" + tests)), 1)
        self.assertEqual(len(found("#[cfg(test)]\nmod tests;\nr.text().await")), 1)


if __name__ == "__main__":
    unittest.main()
