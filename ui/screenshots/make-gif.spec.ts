/**
 * The GIFs must show the colours of their frames: every frame of a test GIF is decoded by the
 * browser and compared with the frame it was made from.
 */
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";
import { cleanupDirs, freshDir } from "../support/e2e-tmp";

const here = path.dirname(fileURLToPath(import.meta.url));

test.afterEach(() => {
  cleanupDirs();
});

test("make-gif keeps the colours of every frame", async ({ page }) => {
  const dir = freshDir("make-gif");
  // Frames with clearly different colours, so each would get a palette of its own.
  const looks = [
    ["#101626", "#ff2a6d", "#05d9e8"],
    ["#101626", "#1f8f3a", "#f5d300"],
    ["#f0f0f0", "#202020", "#7a3cff"],
  ];
  await page.setViewportSize({ width: 320, height: 200 });
  const files: string[] = [];
  for (const [i, [back, first, second]] of looks.entries()) {
    await page.setContent(
      `<body style="margin:0;background:${back};font:20px sans-serif">
         <div style="margin:20px;height:60px;background:${first}"></div>
         <div style="margin:20px;height:60px;color:${second}">Frame ${i} of the check</div>
         <div style="height:20px;background:linear-gradient(90deg,${first},${second})"></div>
       </body>`,
    );
    const file = path.join(dir, `f${i}.png`);
    await page.screenshot({ path: file });
    files.push(file);
  }
  const gif = path.join(dir, "out.gif");
  execFileSync("python", [path.join(here, "make-gif.py"), gif, "100", ...files]);

  const sources = [gif, ...files].map((f) => fs.readFileSync(f).toString("base64"));
  await page.route("https://gif.test/", (route) =>
    route.fulfill({ contentType: "text/html", body: "<body></body>" }),
  );
  await page.goto("https://gif.test/"); // ImageDecoder needs a secure page
  const errors = await page.evaluate(async ([gifData, ...frames]) => {
    const bytes = (data: string) => Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    const pixels = (image: CanvasImageSource) => {
      const context = new OffscreenCanvas(320, 200).getContext("2d")!;
      context.drawImage(image, 0, 0);
      return context.getImageData(0, 0, 320, 200).data;
    };
    const decoder = new ImageDecoder({ data: bytes(gifData!), type: "image/gif" });
    await decoder.completed;
    const result: number[] = [];
    for (const [frameIndex, frame] of frames.entries()) {
      const shown = pixels((await decoder.decode({ frameIndex })).image);
      const source = pixels(await createImageBitmap(new Blob([bytes(frame)])));
      let sum = 0;
      for (let i = 0; i < source.length; i++) sum += Math.abs(source[i]! - shown[i]!);
      result.push(sum / source.length);
    }
    return result;
  }, sources);
  // Mean difference per channel: the palette rounds a little, it must not swap colours.
  for (const error of errors) expect(error).toBeLessThan(6);
});
