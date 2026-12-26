// Adds the skill of this directory to OpenCode. It has no dependency, because
// every agent that installs this directory would install that one too.

import { readFile } from "node:fs/promises"
import { fileURLToPath } from "node:url"

const SKILL = new URL("./skills/openrunner/SKILL.md", import.meta.url)

/**
 * Splits the text of a skill into its description and the text below the
 * front matter. The description is a folded block: indented lines that read
 * as one.
 */
export function parseSkill(text) {
  const parts = /^---\n(.*?)\n---\n(.*)$/s.exec(text.replaceAll("\r\n", "\n"))
  const folded = parts && /^description: >\n((?: +.*(?:\n|$))+)/m.exec(parts[1])
  if (!folded) {
    throw new Error("SKILL.md has no front matter with a folded description")
  }
  const description = folded[1].trim().replace(/\s*\n\s*/g, " ")
  return { description, content: parts[2].trim() }
}

export default {
  id: "openrunner",
  async setup(ctx) {
    const skill = parseSkill(await readFile(SKILL, "utf8"))
    await ctx.skill.transform((editor) => {
      editor.add({
        id: "openrunner",
        name: "openrunner",
        path: fileURLToPath(SKILL),
        ...skill,
      })
    })
  },
}
