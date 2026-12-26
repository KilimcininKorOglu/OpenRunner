// Checks the entry file of the OpenCode plugin with the skill that it ships.

import assert from "node:assert/strict"
import { existsSync } from "node:fs"
import test from "node:test"

import plugin, { parseSkill } from "../../plugins/openrunner/opencode.js"

test("the plugin registers the skill with its text and an existing path", async () => {
  const added = []
  const editor = { add: (skill) => added.push(skill) }
  await plugin.setup({ skill: { transform: async (change) => change(editor) } })

  assert.equal(added.length, 1)
  const [skill] = added
  assert.equal(skill.id, "openrunner")
  assert.match(skill.description, /^Moves the GitHub Actions jobs .* actions\/runner\.$/)
  assert.match(skill.content, /^# OpenRunner\n/)
  assert.ok(existsSync(skill.path))
})

test("a folded description becomes one line and ends at the next key", () => {
  const text = "---\r\nname: a\r\ndescription: >\r\n  one\r\n  two\r\nlicense: MIT\r\n---\r\n\r\nBody\r\n"
  assert.deepEqual(parseSkill(text), { description: "one two", content: "Body" })
})

test("a skill without a folded description is refused", () => {
  assert.throws(() => parseSkill("---\nname: a\n---\nBody"), /no front matter/)
  assert.throws(() => parseSkill("Body"), /no front matter/)
})
