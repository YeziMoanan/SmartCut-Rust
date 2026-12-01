"use strict";
const ppro = require("premierepro");
const { storage } = require("uxp");
const { inspect, apply, checkReopened, samePath, requireSameSnapshot } = require("./host.js");
const fs = storage.localFileSystem;
const id = value => document.getElementById(value);
let pending = null;

function action(button, run) {
    id(button).addEventListener("click", async () => {
        for (const key of ["snapshot", "review", "apply", "verify", "relink"]) id(key).disabled = true;
        try { await run(); }
        catch (e) { id("status").textContent = e.message || String(e); pending = null; }
        finally { id("snapshot").disabled = id("review").disabled = id("verify").disabled = id("relink").disabled = false; id("apply").disabled = !pending; }
    });
}

action("snapshot", async () => {
    pending = null;
    const snap = await inspect(ppro);
    const file = await fs.getFileForSaving("snapshot.json", { types: ["json"] });
    if (!file) return;
    await file.write(JSON.stringify(snap, null, 2));
    id("status").textContent = snap.issues.length ? snap.issues.join("\n") : "已保存快照：" + snap.name;
});

action("review", async () => {
    pending = null;
    const dir = await fs.getFolder();
    if (!dir) return;
    const handoff = JSON.parse(await (await dir.getEntry("handoff.json")).read());
    if (handoff.schema !== 1 || !Array.isArray(handoff.segments) || !handoff.segments.length) throw new Error("不支持的交付清单");
    requireSameSnapshot(await inspect(ppro), handoff.snapshot);
    await dir.getEntry("original-backup.prproj");
    const xml = await dir.getEntry("sequence.xml");
    const srts = [];
    for (const [key, name] of [["simplified","simplified.srt"], ["traditional","traditional.srt"]])
        if (handoff[key]) srts.push((await dir.getEntry(name)).nativePath);
    pending = { dir, handoff, xml, srts };
    id("status").textContent = handoff.snapshot.name + " · " + handoff.segments.length + " 段 · " + handoff.outputFrames + " 帧\n" +
        "双击导入后的剪辑可修剪源片段。仅重建原素材硬切，特效、混音和调色保留在原序列。\n" +
        "准备导入 " + srts.length + " 份字幕，跨切点等省略 " + handoff.omittedSubtitles + " 条。\n" +
        "副本将保存到 " + dir.nativePath + "\\Premiere delivery\\SmartCut Edit.prproj";
});

action("apply", async () => {
    const { dir, handoff, xml, srts } = pending;
    pending = null;
    // Reserve a fresh child directory atomically to avoid clobbering a previous delivery.
    const work = await dir.createFolder("Premiere delivery");
    const target = work.nativePath + "\\SmartCut Edit.prproj";
    if (samePath(target, handoff.snapshot.projectPath)) throw new Error("路径冲突");
    const warnings = await apply(ppro, handoff, { targetPath: target, xmlPath: xml.nativePath, srtPaths: srts });
    id("status").textContent = "已保存 " + target + "\n" +
        (warnings.length ? warnings.join("\n") : (srts.length ? "字幕已导入项目箱，可拖入新序列的字幕轨。" : "本计划没有字幕。"));
});


async function checkCopy(chooseRelink) {
    pending = null;
    const dir = await fs.getFolder();
    if (!dir) return;
    const handoff = JSON.parse(await (await dir.getEntry("handoff.json")).read());
    if (handoff.schema !== 1 || !handoff.snapshot || !Array.isArray(handoff.segments) || !handoff.segments.length)
        throw new Error("不支持的交付清单");
    const work = await dir.getEntry("Premiere delivery");
    const expectedProject = await work.getEntry("SmartCut Edit.prproj");
    let relinkPath = null;
    if (chooseRelink) {
        const media = await fs.getFileForOpening();
        if (!media) return;
        relinkPath = media.nativePath;
    }
    const result = await checkReopened(ppro, handoff, expectedProject.nativePath, relinkPath);
    id("status").textContent = "已核对副本中的 " + result.sequence + "，" + result.segments +
        " 段，" + result.outputFrames + " 帧。来源路径：" + result.source +
        (result.relinked ? "。请播放画面和声音，确认替代素材内容。" : "。");
}
action("verify", () => checkCopy(false));
action("relink", () => checkCopy(true));
