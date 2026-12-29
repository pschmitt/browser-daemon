# SingleFile's page script (single-file.js), which saves a page as one HTML file.
# AGPL-3.0-or-later: it stays a file of its own, not compiled into the binary.
{
  lib,
  stdenvNoCC,
  fetchurl,
  nodejs,
}:
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "single-file-page-script";
  # The npm package has the script built; updating it needs a new `hash`.
  version = "2.42.1";
  src = fetchurl {
    url = "https://registry.npmjs.org/single-file-cli/-/single-file-cli-${finalAttrs.version}.tgz";
    hash = "sha512-NCFFnbRZMWpP5ncKJayss/2UIt6TB5KyhEuKHxXF0XMsduEf3ifgut7t9dj+NXOCHoUNz190snGXIQR8sH+zTg==";
  };
  nativeBuildInputs = [ nodejs ];
  # The bundle is a module that exports the script as a string. Firefox runs it in a
  # sandbox, which needs what the CLI puts before it there (lib/bidi-client.js).
  buildPhase = ''
    runHook preBuild
    cp lib/single-file-bundle.js bundle.mjs
    node --input-type=module -e '
      import { readFileSync, writeFileSync } from "node:fs";
      const { script, webStreamsPonyfill } = await import(process.cwd() + "/bundle.mjs");
      if (!script.includes("singlefile")) throw new Error("no SingleFile script in the bundle");
      writeFileSync("single-file.js", script);
      const globals = readFileSync("lib/bidi-client.js", "utf8").match(/^function installSandboxGlobals\(\) \{\n[^]*?\n\}$/m);
      if (!globals || !webStreamsPonyfill) throw new Error("no Firefox sandbox globals");
      writeFileSync("single-file-firefox.js", webStreamsPonyfill + ";\n(" + globals[0] + ")();\n");
    '
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    install -Dm644 -t $out single-file.js single-file-firefox.js LICENSE
    runHook postInstall
  '';
  meta = {
    description = "SingleFile's script to save a page as one HTML file";
    homepage = "https://github.com/gildas-lormeau/single-file-cli";
    license = lib.licenses.agpl3Plus;
  };
})
