"""Unit tests for tools/gen-third-party.py: which packages count as shipped,
which licences are accepted, which files are a package's licence texts, and
that the file it writes is the same file every time.

    python3 -m unittest tools/tests/test_gen_third_party.py
"""
import importlib.util
import pathlib
import re
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("gen_third_party", HERE.parent / "gen-third-party.py")
tp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tp)


class Dir:
    """A throwaway package directory with only the files a test writes."""

    def __init__(self):
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)

    def write(self, rel, text="text of " + "a licence"):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
        return p

    def close(self):
        self.dir.cleanup()


class WithDir(unittest.TestCase):
    def setUp(self):
        self.d = Dir()

    def tearDown(self):
        self.d.close()


ALLOWED = {"MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "ISC", "MPL-2.0"}


class Expressions(unittest.TestCase):
    def test_a_single_allowed_licence_is_accepted(self):
        self.assertTrue(tp.acceptable("MIT", ALLOWED))

    def test_a_single_licence_nobody_weighed_is_refused(self):
        self.assertFalse(tp.acceptable("GPL-3.0-only", ALLOWED))

    def test_a_choice_is_accepted_when_one_side_is(self):
        self.assertTrue(tp.acceptable("GPL-3.0-only OR MIT", ALLOWED))

    def test_a_conjunction_needs_every_side(self):
        self.assertTrue(tp.acceptable("Apache-2.0 AND ISC", ALLOWED))
        self.assertFalse(tp.acceptable("Apache-2.0 AND GPL-3.0-only", ALLOWED))

    def test_and_binds_tighter_than_or(self):
        # MIT OR (Apache-2.0 AND GPL): the MIT side is enough.
        self.assertTrue(tp.acceptable("MIT OR Apache-2.0 AND GPL-3.0-only", ALLOWED))
        # (GPL AND MIT) OR GPL: neither side is acceptable.
        self.assertFalse(tp.acceptable("GPL-3.0-only AND MIT OR GPL-2.0-only", ALLOWED))

    def test_parentheses_group(self):
        self.assertTrue(tp.acceptable("(MIT OR Apache-2.0) AND ISC", ALLOWED))
        self.assertFalse(tp.acceptable("(MIT OR Apache-2.0) AND GPL-3.0-only", ALLOWED))

    def test_an_exception_is_part_of_the_licence_it_follows(self):
        self.assertTrue(tp.acceptable("Apache-2.0 WITH LLVM-exception", ALLOWED))
        # An exception nobody listed is not waved through on its licence's name.
        self.assertFalse(tp.acceptable("Apache-2.0 WITH Some-exception", ALLOWED))

    def test_the_old_slash_means_or(self):
        self.assertTrue(tp.acceptable("MIT/Apache-2.0", ALLOWED))
        self.assertTrue(tp.acceptable("GPL-3.0-only/MIT", ALLOWED))

    def test_no_expression_is_refused(self):
        self.assertFalse(tp.acceptable("", ALLOWED))
        self.assertFalse(tp.acceptable(None, ALLOWED))

    def test_a_broken_expression_is_refused_not_guessed(self):
        self.assertFalse(tp.acceptable("MIT OR", ALLOWED))
        self.assertFalse(tp.acceptable("(MIT", ALLOWED))
        self.assertFalse(tp.acceptable("MIT Apache-2.0", ALLOWED))


class StandardTexts(unittest.TestCase):
    """A package with no licence file gets the standard text of a licence it
    offers: one that needs no invented copyright line when there is one."""

    HAVE = ["Apache-2.0", "MPL-2.0", "MIT", "BSD-3-Clause"]

    def test_apache_is_preferred_because_it_names_no_holder(self):
        self.assertEqual(tp.standard_ids("MIT OR Apache-2.0", self.HAVE), ["Apache-2.0"])
        self.assertEqual(tp.standard_ids("Zlib OR Apache-2.0 OR MIT", self.HAVE), ["Apache-2.0"])

    def test_a_single_licence_is_itself(self):
        self.assertEqual(tp.standard_ids("MIT", self.HAVE), ["MIT"])
        self.assertEqual(tp.standard_ids("BSD-3-Clause", self.HAVE), ["BSD-3-Clause"])
        self.assertEqual(tp.standard_ids("MPL-2.0", self.HAVE), ["MPL-2.0"])

    def test_a_conjunction_needs_every_text(self):
        self.assertEqual(tp.standard_ids("MIT AND BSD-3-Clause", self.HAVE), ["MIT", "BSD-3-Clause"])

    def test_a_licence_with_no_standard_text_here_is_none(self):
        self.assertIsNone(tp.standard_ids("Zlib", self.HAVE))
        self.assertIsNone(tp.standard_ids("MIT AND Zlib", self.HAVE))

    def test_the_holders_are_the_authors_without_their_addresses(self):
        self.assertEqual(tp.holders("block2", ["Mads Marquart <mads@example.org>", "Second Person"]),
                         "Mads Marquart, Second Person")

    def test_no_authors_names_the_package(self):
        self.assertEqual(tp.holders("block2", []), "the block2 authors")
        self.assertEqual(tp.holders("block2", ["<only@example.org>"]), "the block2 authors")


def package(pid, name, source="registry+https://example", **more):
    return {"id": pid, "name": name, "version": "1.0.0", "source": source, **more}


def node(pid, *deps):
    return {"id": pid, "deps": [{"pkg": d, "dep_kinds": [{"kind": k}]} for d, k in deps]}


class Shipped(unittest.TestCase):
    def metadata(self):
        return {
            "workspace_members": ["m"],
            "packages": [
                package("m", "ours", source=None), package("a", "a"), package("b", "b"),
                package("c", "c"), package("d", "d"), package("p", "our-path", source=None),
                package("e", "e"), package("x", "unreached"),
            ],
            "resolve": {"nodes": [
                node("m", ("a", None), ("b", "build"), ("c", "dev"), ("p", None)),
                node("a", ("d", None)), node("b"), node("c"), node("d"),
                node("p", ("e", None)), node("e"), node("x"),
            ]},
        }

    def names(self):
        return sorted(p["name"] for p in tp.shipped(self.metadata()))

    def test_normal_and_build_dependencies_ship_and_so_do_theirs(self):
        self.assertIn("a", self.names())
        self.assertIn("b", self.names())
        self.assertIn("d", self.names())

    def test_a_development_dependency_does_not_ship(self):
        self.assertNotIn("c", self.names())

    def test_our_own_packages_are_not_third_party_but_what_they_use_is(self):
        self.assertNotIn("ours", self.names())
        self.assertNotIn("our-path", self.names())
        self.assertIn("e", self.names())

    def test_a_package_nothing_reaches_does_not_ship(self):
        self.assertNotIn("unreached", self.names())

    def test_a_dependency_that_is_both_normal_and_development_ships(self):
        m = self.metadata()
        m["resolve"]["nodes"][0]["deps"][2]["dep_kinds"] = [{"kind": "dev"}, {"kind": None}]
        self.assertIn("c", sorted(p["name"] for p in tp.shipped(m)))


class Released(unittest.TestCase):
    """What is read is what is published. From 2026-11-21 to 2026-12-15 the
    Linux agent was read without its tray, and its file lacked the 34
    packages the tray brings."""

    def test_the_features_a_release_is_built_with_are_the_ones_read(self):
        # The release workflow lives where releases are built, the repository
        # this tree sits in as probe/; a tree exported on its own has none.
        path = HERE.parent.parent.parent / ".github" / "workflows" / "release.yml"
        if not path.is_file():
            self.skipTest("no release workflow above this tree (built and signed elsewhere)")
        release = path.read_text(encoding="utf-8")
        built = set(re.findall(r"^\s+cargo build .*--features[ =](\S+)", release, re.MULTILINE))
        self.assertTrue(built, "no build with a feature found: the workflow changed its words")
        read = {f.split("/")[-1] for f in tp.RELEASED_WITH.values()}
        self.assertEqual(read, built)

    def test_the_linux_agent_is_read_with_its_tray_and_no_other_system_is(self):
        for program, manifest, triples in tp.PROGRAMS:
            for triple in triples:
                asked = tp.metadata_command(program, manifest, triple)
                tray = program == "the agent" and "linux" in triple
                self.assertEqual("hopsense-agent/tray-linux" in asked, tray, (program, triple))

    def test_the_committed_file_names_what_the_tray_is_made_of(self):
        text = tp.OUT.read_text(encoding="utf-8")
        for name in ("ksni", "zbus", "zvariant", "async-io"):
            self.assertRegex(text, rf"(?m)^{name} \d")


class LicenceFiles(WithDir):
    def test_the_usual_names_at_the_root_are_found_in_order(self):
        d = self.d
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "COPYING", "NOTICE", "UNLICENSE", "license.md", "LICENCE.txt",
                     "COPYRIGHT", "LICENSE-BoringSSL"):
            d.write(name)
        self.assertEqual([p.name for p in tp.licence_files(d.root)],
                         ["COPYING", "COPYRIGHT", "LICENCE.txt", "LICENSE-APACHE", "LICENSE-BoringSSL", "LICENSE-MIT",
                          "NOTICE", "UNLICENSE", "license.md"])

    def test_other_files_are_not_licences(self):
        d = self.d
        d.write("README.md"); d.write("Cargo.toml"); d.write("src/lib.rs"); d.write("licensing-notes.md")
        self.assertEqual(tp.licence_files(d.root), [])

    def test_source_code_named_like_a_licence_is_not_one(self):
        d = self.d
        d.write("copying.rs"); d.write("license.c"); d.write("LICENSE")
        self.assertEqual([p.name for p in tp.licence_files(d.root)], ["LICENSE"])

    def test_a_licenses_folder_at_the_root_is_read(self):
        d = self.d
        d.write("LICENSES/MIT.txt"); d.write("LICENSES/Apache-2.0.txt")
        self.assertEqual([p.name for p in tp.licence_files(d.root)], ["Apache-2.0.txt", "MIT.txt"])

    def test_files_below_the_root_are_listed_apart_however_deep(self):
        d = self.d
        d.write("LICENSE"); d.write("third_party/fiat/LICENSE"); d.write("src/copying.rs")
        d.write("a/b/c/d/e/LICENSE")
        self.assertEqual(tp.deeper_files(d.root), ["a/b/c/d/e/LICENSE", "third_party/fiat/LICENSE"])

    def test_the_licenses_folder_is_not_also_a_deeper_file(self):
        d = self.d
        d.write("LICENSES/MIT.txt")
        self.assertEqual(tp.deeper_files(d.root), [])


class Deeper(WithDir):
    """A licence file below a package's root belongs to something the package
    carries inside it. Each one is either sent along or said not to be built."""

    def test_a_listed_file_is_sent_along(self):
        d = self.d
        d.write("third_party/fiat/LICENSE")
        got = tp.deeper_for("ring", "0.17.14", d.root, set(),
                            carried={"ring": ["third_party/fiat/LICENSE"]}, not_built={})
        self.assertEqual([p.name for p in got], ["LICENSE"])

    def test_a_file_nobody_listed_stops_the_run_and_names_itself(self):
        d = self.d
        d.write("vendor/zstd/LICENSE")
        with self.assertRaises(tp.Problem) as e:
            tp.deeper_for("zstd-sys", "2.0.0", d.root, set(), carried={}, not_built={})
        self.assertIn("zstd-sys 2.0.0", str(e.exception))
        self.assertIn("vendor/zstd/LICENSE", str(e.exception))

    def test_a_listed_file_that_is_gone_stops_the_run(self):
        d = self.d
        with self.assertRaises(tp.Problem) as e:
            tp.deeper_for("ring", "0.18.0", d.root, set(),
                          carried={"ring": ["third_party/fiat/LICENSE"]}, not_built={})
        self.assertIn("third_party/fiat/LICENSE", str(e.exception))

    def test_a_file_said_not_to_be_built_is_left_out(self):
        d = self.d
        d.write("vendor/dbus/COPYING")
        got = tp.deeper_for("libdbus-sys", "0.2.7", d.root, {"default", "pkg-config"}, carried={},
                            not_built={"libdbus-sys": (["vendor/dbus/COPYING"], {"vendored"})})
        self.assertEqual(got, [])

    def test_it_is_not_left_out_once_the_feature_that_builds_it_is_on(self):
        d = self.d
        d.write("vendor/dbus/COPYING")
        with self.assertRaises(tp.Problem) as e:
            tp.deeper_for("libdbus-sys", "0.2.7", d.root, {"default", "vendored"}, carried={},
                          not_built={"libdbus-sys": (["vendor/dbus/COPYING"], {"vendored"})})
        self.assertIn("vendored", str(e.exception))


class Texts(unittest.TestCase):
    def test_the_same_text_gets_one_number(self):
        t = tp.Texts()
        self.assertEqual(t.add("Permission is hereby granted"), 1)
        self.assertEqual(t.add("Something else"), 2)
        self.assertEqual(t.add("Permission is hereby granted"), 1)

    def test_layout_alone_does_not_make_a_new_text(self):
        t = tp.Texts()
        a = t.add("Permission is hereby\ngranted,  free of charge\n")
        b = t.add("Permission is hereby granted,\r\nfree of charge")
        self.assertEqual(a, b)

    def test_a_different_holder_is_a_different_text(self):
        t = tp.Texts()
        self.assertNotEqual(t.add("Copyright (c) One\n\nPermission"), t.add("Copyright (c) Two\n\nPermission"))

    def test_the_first_spelling_is_the_one_printed_with_unix_line_ends(self):
        t = tp.Texts()
        t.add("line one  \r\nline two\r\n\r\n")
        t.add("line one line two")
        self.assertEqual(t.printed(1), "line one\nline two")

    def test_bytes_that_are_not_utf8_do_not_stop_the_run(self):
        t = tp.Texts()
        n = t.add(tp.decode(b"Copyright \xa9 Someone"))
        self.assertIn("Someone", t.printed(n))


class WebPackages(unittest.TestCase):
    LOCK = {"packages": {
        "": {"name": "hopsense-panel-web"},
        "node_modules/react": {"version": "19.2.0", "license": "MIT"},
        "node_modules/@tauri-apps/api": {"version": "2.9.0", "license": "Apache-2.0 OR MIT"},
        "node_modules/vite": {"version": "7.1.0", "license": "MIT", "dev": True},
        "node_modules/a/node_modules/scheduler": {"version": "0.27.0", "license": "MIT"},
        "node_modules/linked": {"link": True},
    }}

    def test_what_the_page_ships_is_every_package_that_is_not_development_only(self):
        got = tp.web_packages(self.LOCK)
        self.assertEqual([(p["name"], p["version"]) for p in got],
                         [("@tauri-apps/api", "2.9.0"), ("react", "19.2.0"), ("scheduler", "0.27.0")])

    def test_each_keeps_where_it_is_installed(self):
        got = {p["name"]: p["path"] for p in tp.web_packages(self.LOCK)}
        self.assertEqual(got["scheduler"], "node_modules/a/node_modules/scheduler")


class Written(unittest.TestCase):
    def entries(self):
        t = tp.Texts()
        one = t.add("Copyright (c) One\n\nPermission is hereby granted")
        two = t.add("Apache License")
        packages = [
            tp.Entry("zeta", "2.0.0", "MIT", ["the agent"], "https://example.org/zeta", [one], False),
            tp.Entry("alpha", "1.0.0", "MIT OR Apache-2.0", ["the details window", "the agent"], "", [one, two], False),
            tp.Entry("nofile", "0.1.0", "Apache-2.0", ["the agent"], "", [two], True),
        ]
        return packages, t

    def test_packages_are_in_name_order_whatever_order_they_came_in(self):
        packages, t = self.entries()
        out = tp.render(packages, [], [], t)
        self.assertLess(out.index("alpha 1.0.0"), out.index("nofile 0.1.0"))
        self.assertLess(out.index("nofile 0.1.0"), out.index("zeta 2.0.0"))

    def test_the_same_input_writes_the_same_file(self):
        packages, t = self.entries()
        self.assertEqual(tp.render(packages, [], [], t), tp.render(list(reversed(packages)), [], [], t))

    def test_each_text_is_printed_once_under_its_number(self):
        packages, t = self.entries()
        out = tp.render(packages, [], [], t)
        self.assertEqual(out.count("Permission is hereby granted"), 1)
        self.assertEqual(out.count("Apache License"), 1)

    def test_a_package_with_no_licence_file_says_so(self):
        packages, t = self.entries()
        out = tp.render(packages, [], [], t)
        block = out[out.index("nofile 0.1.0"):out.index("zeta 2.0.0")]
        self.assertIn("no licence file", block)
        block = out[out.index("alpha 1.0.0"):out.index("nofile 0.1.0")]
        self.assertNotIn("no licence file", block)

    def test_the_file_ends_with_one_newline_and_has_no_trailing_spaces(self):
        packages, t = self.entries()
        out = tp.render(packages, [], [], t)
        self.assertTrue(out.endswith("\n") and not out.endswith("\n\n"))
        self.assertFalse([line for line in out.split("\n") if line != line.rstrip()])


class Check(WithDir):
    def test_a_file_equal_to_what_would_be_written_passes(self):
        d = self.d
        p = d.write("THIRD-PARTY-LICENSES.txt", "same\n")
        self.assertIsNone(tp.difference(p, "same\n"))

    def test_a_stale_file_fails_and_says_how_to_write_it(self):
        d = self.d
        p = d.write("THIRD-PARTY-LICENSES.txt", "old\n")
        said = tp.difference(p, "new\n")
        self.assertIn("gen-third-party.py", said)

    def test_a_missing_file_fails(self):
        d = self.d
        self.assertIn("gen-third-party.py", tp.difference(d.root / "absent.txt", "new\n"))


if __name__ == "__main__":
    unittest.main()
