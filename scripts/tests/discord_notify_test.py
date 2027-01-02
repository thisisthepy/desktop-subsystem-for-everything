"""The messages of .github/scripts/discord/notify.py, and the forms whose answers it reads."""
import importlib.util
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("notify", ROOT / ".github/scripts/discord/notify.py")
notify = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(notify)
DSX, DSA = "thisisthepy/desktop-subsystem-for-everything", "thisisthepy/desktop-subsystem-for-android"


def issue(body, labels=("bug",), title="[Bug] It stops"):
    return {"number": 7, "title": title, "html_url": "https://github.com/x/y/issues/7", "body": body, "created_at": "2027-01-02T00:00:00Z",
            "labels": [{"name": name} for name in labels], "user": {"login": "somebody", "html_url": "https://github.com/somebody", "avatar_url": "https://a/b.png"}}


def filled(which, what="The window turns black."):
    return f"### 🧭 Which one is it?\r\n\r\n{which}\r\n\r\n### 💥 What happened?\r\n\r\n{what}\r\n\r\n### 🏷️ Version\r\n\r\n0.0.2\r\n\r\n### 📜 Logs\r\n\r\n_No response_"


class Messages(unittest.TestCase):
    def test_every_choice_of_the_forms_has_its_channel(self):
        for form in sorted((ROOT / ".github/ISSUE_TEMPLATE").glob("[0-9]-*.yml")):
            text = form.read_text(encoding="utf-8")
            choices = re.findall(r'^ +- "(.+: .+)"$', text, re.M)
            self.assertEqual([notify.message_of_issue(issue(filled(choice)), DSX)[0] for choice in choices], ["DSA", "DSL", "DSW", "DSG", "DSX"], form.name)
            workflow = (ROOT / ".github/workflows/discord.yml").read_text(encoding="utf-8")
            for which in notify.SUBSYSTEMS:
                self.assertIn(f"DISCORD_ISSUE_{which}: ${{{{ secrets.DISCORD_ISSUE_{which} }}}}", workflow)
            for asked in ("Which one is it?", "Version" if "feature" not in form.name else "What do you want to do?"):
                self.assertRegex(text, rf"label: .*{re.escape(asked)}", form.name)

    def test_an_issue_without_the_form_goes_by_its_repository(self):
        self.assertEqual(notify.message_of_issue(issue("DSL is in the text alone"), DSA)[0], "DSA")
        self.assertEqual(notify.message_of_issue(issue(None), DSX)[0], "DSX")

    def test_nobody_is_called_and_no_picture_is_sent(self):
        _, message = notify.message_of_issue(issue(filled("🐧 DSL: Linux", "@everyone look ![x](https://e/x.png) <!-- hidden --> here " + "word " * 300)), DSX)
        self.assertEqual(message["allowed_mentions"], {"parse": []})
        said = message["embeds"][0]["description"]
        self.assertNotIn("x.png", said)
        self.assertNotIn("hidden", said)
        self.assertLess(len(said), 405)
        self.assertEqual([(field["name"], field["value"]) for field in message["embeds"][0]["fields"]], [("Version", "0.0.2")])

    def test_versions_are_told_and_images_are_not(self):
        release = {"html_url": "https://r", "body": "## Install\nRun it.", "published_at": "2027-01-02T00:00:00Z", "prerelease": True, "draft": False}
        self.assertTrue(notify.is_version({**release, "tag_name": "v1.1.2"}))
        self.assertTrue(notify.is_version({**release, "tag_name": "v2.0.0-alpha.1"}))
        self.assertFalse(notify.is_version({**release, "tag_name": "android-17.0.0-16373615-16.2"}))
        self.assertFalse(notify.is_version({**release, "tag_name": "v1.1.2", "draft": True}))
        message = notify.message_of_release({**release, "tag_name": "v0.0.2"}, DSX)
        self.assertEqual(message["embeds"][0]["title"], "DSX v0.0.2")
        self.assertIn("**Install**", message["embeds"][0]["description"])
        self.assertIn("pre-release", message["content"])


if __name__ == "__main__":
    unittest.main()
