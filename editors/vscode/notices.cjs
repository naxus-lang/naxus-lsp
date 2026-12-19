const fs = require("node:fs");
const {packages} = require("./package-lock.json");
const notices = [];
for (const [dir, metadata] of Object.entries(packages)) {
  if (!dir || metadata.dev) continue;
  const license = fs.readdirSync(dir).find(file => /^license(\.|$)/i.test(file));
  if (!license) throw Error("Missing license for " + dir);
  notices.push(dir.split("node_modules/").pop() + " " + metadata.version + "\n" +
    fs.readFileSync(dir + "/" + license, "utf8"));
}
fs.writeFileSync("out/THIRD_PARTY.txt", notices.join("\n\n"));
fs.copyFileSync("../../LICENSE", "LICENSE");
