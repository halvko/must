#!/usr/bin/env python3
"""Offline tests of todo-check.py's parsing: TODO form, mentions and closing
keywords."""

import importlib.util
import pathlib
import sys
import unittest

sys.dont_write_bytecode = True

spec = importlib.util.spec_from_file_location(
    "todo_check", pathlib.Path(__file__).with_name("todo-check.py"))
todo_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(todo_check)

REPO = "halvko/must"


def todos(text):
    return todo_check.todos_in_line(text)


def closes(text):
    return [int(n) for n in todo_check.closing_keywords(REPO).findall(text)]


class Form(unittest.TestCase):
    def test_the_written_form_names_its_issue(self):
        self.assertEqual(todos("// TODO(#5): x"), [5])
        self.assertEqual(todos("// TODO(#5): `x` is wrong"), [5])

    def test_any_other_form_is_malformed(self):
        for text in ["// TODO: halvko/must#5: x", "// TODO: #5: x",
                     "// TODO(#5)", "(TODO(#5))", "// TODO(5): x",
                     "// TODO: fix this", "// TODO(other/repo#5): x"]:
            self.assertEqual(todos(text), [None], text)

    def test_backticks_make_a_mention(self):
        self.assertEqual(todos("a `TODO:` naming its issue"), [])
        self.assertEqual(todos("/// a `// TODO(#N): x` comment"), [])

    def test_a_word_containing_todo_is_no_todo(self):
        self.assertEqual(todos("TODOs and todo!()"), [])


class Closing(unittest.TestCase):
    def test_each_reference_form(self):
        self.assertEqual(closes("Fixes #12"), [12])
        self.assertEqual(closes("closes: halvko/must#13"), [13])
        self.assertEqual(
            closes("Resolved https://github.com/halvko/must/issues/14"), [14])

    def test_no_keyword_or_another_repo_closes_nothing(self):
        self.assertEqual(closes("see #15"), [])
        self.assertEqual(closes("fixes other/repo#16"), [])
        self.assertEqual(closes("prefixes #17"), [])


if __name__ == "__main__":
    unittest.main()
