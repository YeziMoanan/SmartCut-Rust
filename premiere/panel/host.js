"use strict";

// Store ticks as decimal strings. Premiere ticks exceed Number's exact range on long media.
const samePath = (a, b) => a.replace(/\\/g, "/").toLowerCase() === b.replace(/\\/g, "/").toLowerCase();
const getTicks = async (item, method) => String((await item[method]()).ticks);
const identity = async obj => String(await obj.guid.toString());

async function readTrack(ppro, track, index, kind, issues) {
    const prefix = (kind === "video" ? "V" : "A") + (index + 1);
    const items = await track.getTrackItems(1, false);
    const transitions = await track.getTrackItems(2, false);
    const muted = !!(await track.isMuted());
    if (transitions.length) issues.push(prefix + " 含转场");
    if (items.length && muted) issues.push(prefix + " 已静音或停用");
    const clips = [];
    for (const item of items) {
        if (await item.isDisabled()) issues.push(prefix + " 含停用片段");
        if (Number(await item.getSpeed()) !== 1 || await item.isSpeedReversed()) issues.push(prefix + " 含变速或倒放");
        if (kind === "video" && await item.isAdjustmentLayer()) issues.push(prefix + " 含调整图层");
        const pi = await item.getProjectItem();
        const cp = await ppro.ClipProjectItem.cast(pi);
        if (!cp || await cp.isSequence() || await cp.isOffline() || await cp.isMergedClip() || await cp.isMulticamClip()) {
            issues.push(prefix + " 含嵌套、多机位、合并或脱机素材");
            continue;
        }
        const clip = { track: index, projectItem: String(await pi.getId()), path: await cp.getMediaFilePath(),
            start: await getTicks(item, "getStartTime"), end: await getTicks(item, "getEndTime"),
            sourceIn: await getTicks(item, "getInPoint"), sourceOut: await getTicks(item, "getOutPoint") };
        clips.push(clip);
    }
    return { id: track.id, name: track.name, muted, clips };
}

async function inspect(ppro) {
    const project = await ppro.Project.getActiveProject();
    const sequence = project && await project.getActiveSequence();
    if (!project || !project.path || !sequence) throw new Error("请先保存独立工程并激活序列");
    const issues = [];
    const size = await sequence.getFrameSize();
    const snap = { schema: 1, projectPath: project.path, projectId: await identity(project),
        sequenceId: await identity(sequence), name: sequence.name, ticksPerFrame: String(await sequence.getTimebase()),
        zeroPoint: await getTicks(sequence, "getZeroPoint"), width: size.width, height: size.height,
        tracks: [], video: [], audio: [], issues };
    if (snap.zeroPoint !== "0") issues.push("序列包含非零起始时间码");
    if (await sequence.getCaptionTrackCount()) issues.push("当前序列已有字幕轨，请用无字幕的源序列准备剪辑");
    for (const [kind, countFn, trackFn] of [["video", "getVideoTrackCount", "getVideoTrack"], ["audio", "getAudioTrackCount", "getAudioTrack"]]) {
        const count = await sequence[countFn]();
        for (let i = 0; i < count; ++i) {
            const track = await readTrack(ppro, await sequence[trackFn](i), i, kind, issues);
            snap.tracks.push({ kind, index: i, id: track.id, name: track.name, muted: track.muted });
            snap[kind].push(...track.clips);
        }
    }
    if (snap.video.length !== 1 || snap.audio.length > 1) issues.push("需要单个视频片段及至多一个同源音频片段");
    return snap;
}

function stable(value) {
    if (Array.isArray(value)) return value.map(stable);
    if (value && typeof value === "object") return Object.fromEntries(Object.keys(value).sort().map(key => [key, stable(value[key])]));
    return value;
}
function requireSameSnapshot(a, b) {
    if (a.issues.length || JSON.stringify(stable(a)) !== JSON.stringify(stable(b))) throw new Error("序列内容或轨道状态已变化，请重新读取快照");
}

async function verifySequence(ppro, sequence, handoff, expectedSource = handoff.snapshot.video[0].path) {
    if (String(await sequence.getTimebase()) !== handoff.ticksPerFrame) throw new Error("导入序列帧率不匹配");
    const ticks = frame => (BigInt(frame) * BigInt(handoff.ticksPerFrame)).toString();
    for (const [kind, countFn, trackFn] of [["video", "getVideoTrackCount", "getVideoTrack"], ["audio", "getAudioTrackCount", "getAudioTrack"]]) {
        const groups = [];
        for (let i = 0; i < await sequence[countFn](); i++) {
            const clips = await (await sequence[trackFn](i)).getTrackItems(1, false);
            if (clips.length) groups.push(clips);
        }
        if (kind === "audio" && !handoff.audio) {
            if (groups.length) throw new Error("输出含意外音轨");
            continue;
        }
        if (groups.length !== 1 || groups[0].length !== handoff.segments.length) throw new Error("导入片段或活动轨道数不匹配");
        for (let i = 0; i < groups[0].length; i++) {
            const item = groups[0][i], row = handoff.segments[i];
            const cp = await ppro.ClipProjectItem.cast(await item.getProjectItem());
            if (!cp || await cp.isOffline() || !samePath(await cp.getMediaFilePath(), expectedSource))
                throw new Error("导入素材脱机或路径不匹配，请在工程副本中重链接");
            for (const [method, frame] of [["getStartTime", row.outputFrames[0]], ["getEndTime", row.outputFrames[1]], ["getInPoint", row.sourceFrames[0]], ["getOutPoint", row.sourceFrames[1]]]) {
                if (await getTicks(item, method) !== ticks(frame)) throw new Error("导入剪点不匹配，段 " + (i + 1));
            }
        }
    }
}

// Reopen the saved delivery in Premiere, activate the SmartCut sequence, and
// check the live host state without importing or saving anything.
async function checkReopened(ppro, handoff, copyPath, relinkPath) {
    const copy = await ppro.Project.getActiveProject();
    if (!copy || !samePath(copy.path, copyPath) || samePath(copy.path, handoff.snapshot.projectPath))
        throw new Error("请打开此交付文件夹中的 SmartCut Edit.prproj 副本");
    const sequence = await copy.getActiveSequence();
    if (!sequence || await identity(sequence) === handoff.snapshot.sequenceId)
        throw new Error("请激活导入的 SmartCut 剪辑序列");
    const expected = relinkPath || handoff.snapshot.video[0].path;
    await verifySequence(ppro, sequence, handoff, expected);
    return { sequence: sequence.name, source: expected, segments: handoff.segments.length,
        outputFrames: handoff.outputFrames, relinked: !!relinkPath };
}

async function apply(ppro, handoff, files, snapshot = inspect) {
    const source = await ppro.Project.getActiveProject();
    requireSameSnapshot(await snapshot(ppro), handoff.snapshot);
    if (samePath(files.targetPath, source.path)) throw new Error("交付工程必须使用新路径");
    const existingSequences = new Set(await Promise.all((await source.getSequences()).map(identity)));
    if (!await source.saveAs(files.targetPath)) throw new Error("工程另存失败");
    const copy = await ppro.Project.getActiveProject();
    if (!samePath(copy.path, files.targetPath)) throw new Error("活动工程未切换到指定副本");
    const bin = await copy.getRootItem();
    if (!await copy.importFiles([files.xmlPath], true, bin, false)) throw new Error("序列 XML 导入失败，可在副本中手工导入");
    const added = [];
    for (const seq of await copy.getSequences()) if (!existingSequences.has(await identity(seq))) added.push(seq);
    if (added.length !== 1) throw new Error("无法唯一识别导入的序列，请在副本中复核");
    await verifySequence(ppro, added[0], handoff);
    if (!await copy.openSequence(added[0]) || !await copy.save()) throw new Error("新序列激活或保存失败");
    const warnings = [];
    for (const path of files.srtPaths) {
        try {
            if (!await copy.importFiles([path], true, bin, false)) throw new Error("导入失败");
        } catch (err) { warnings.push(path + "：" + err.message); }
    }
    if (files.srtPaths.length && !await copy.save()) warnings.push("字幕导入后的保存失败，请手动保存副本");
    return warnings;
}

module.exports = { inspect, apply, checkReopened, samePath, verifySequence, requireSameSnapshot };
