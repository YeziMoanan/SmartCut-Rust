"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { apply, inspect, checkReopened, requireSameSnapshot } = require("../panel/host.js");
const handoff = { snapshot: { issues: [], video: [{ path: "C:\\media.mp4" }] },
    ticksPerFrame: "8467200000", audio: false, segments: [{ sourceFrames:[360,420],outputFrames:[0,60] }] };
const files = {targetPath:"C:\\delivery\\edit.prproj", xmlPath:"C:\\delivery\\sequence.xml", srtPaths:["simp.srt","trad.srt"]};

function fixture({switchProject=true,badCut=false,badSubtitle=false}={}) {
    const log = [];
    const item = {getProjectItem:async()=>({}),getStartTime:()=>({ticks:"0"}),getEndTime:()=>({ticks:String(60n*8467200000n)}),
        getInPoint:()=>({ticks:String(360n*8467200000n)}),getOutPoint:()=>({ticks:String(BigInt(badCut?419:420)*8467200000n)})};
    const originalSeq={guid:"orig"};
    const editedSeq={guid:"new",getTimebase:()=>"8467200000",getVideoTrackCount:()=>1,getAudioTrackCount:()=>0,
        getVideoTrack:()=>({getTrackItems:()=>[item]})};
    const source={path:"C:\\original.prproj",getSequences:()=>[originalSeq],
        saveAs:async path=>{log.push("saveAs");if(switchProject)active=copy;return path===files.targetPath;}};
    let active=source;
    const copy={path:files.targetPath,getRootItem:()=>({}),getSequences:()=>[originalSeq,editedSeq],openSequence:()=>true,
        importFiles:async paths=>{log.push("import:"+paths[0]);return !badSubtitle || paths[0]!=="trad.srt";},save:()=>{log.push("save");return true;}};
    return {ppro:{Project:{getActiveProject:()=>active},ClipProjectItem:{cast:()=>({isOffline:()=>false,getMediaFilePath:()=>"C:\\media.mp4"})}}, log};
}
test("different project or sequence snapshot aborts before Save As", async()=>{
    const {ppro,log}=fixture();
    await assert.rejects(()=>apply(ppro,handoff,files,()=>({...handoff.snapshot,sequenceId:"changed"})),/重新读取/);
    assert.deepEqual(log,[]);
    assert.doesNotThrow(()=>requireSameSnapshot({issues:[],a:1},{a:1,issues:[]}));
});
test("wrong active copy aborts before XML or captions can be imported",async()=>{
    const {ppro,log}=fixture({switchProject:false});
    await assert.rejects(()=>apply(ppro,handoff,files,()=>handoff.snapshot),/指定副本/);
    assert.deepEqual(log,["saveAs"]);
});
test("source clip interval checked before reporting or saving a verified edit",async()=>{
    const {ppro,log}=fixture({badCut:true});
    await assert.rejects(()=>apply(ppro,handoff,files,()=>handoff.snapshot),/剪点不匹配/);
    assert.deepEqual(log,["saveAs","import:"+files.xmlPath]);
});
test("valid edit saves independently of an optional caption failure",async()=>{
    const {ppro,log}=fixture({badSubtitle:true});
    const warnings=await apply(ppro,handoff,files,()=>handoff.snapshot);
    assert.deepEqual(log,["saveAs","import:"+files.xmlPath,"save","import:simp.srt","import:trad.srt","save"]);
    assert.equal(warnings.length,1);
});
test("host snapshot exposes reversed or muted footage before editing",async()=>{
    const item={getProjectItem:()=>({getId:()=>7}),isDisabled:()=>false,getSpeed:()=>1,isSpeedReversed:()=>true,isAdjustmentLayer:()=>false};
    for(const m of ["getStartTime","getEndTime","getInPoint","getOutPoint"])item[m]=()=>({ticks:"254016000000"});
    const seq={guid:"s",name:"test",getFrameSize:()=>({width:1280,height:720}),getTimebase:()=>"8467200000",getZeroPoint:()=>({ticks:"0"}),
        getCaptionTrackCount:()=>0,getVideoTrackCount:()=>1,getAudioTrackCount:()=>0,getVideoTrack:()=>({id:1,name:"V1",isMuted:()=>true,getTrackItems:type=>type===1?[item]:[]})};
    const snapshot=await inspect({Project:{getActiveProject:()=>({path:"project.prproj",guid:"p",getActiveSequence:()=>seq})},
        ClipProjectItem:{cast:()=>({isSequence:()=>false,isOffline:()=>false,isMergedClip:()=>false,isMulticamClip:()=>false,getMediaFilePath:()=>"a.mp4"})}});
    assert.equal(snapshot.video.length,1);assert.equal(snapshot.issues.length,2);
});

test("reopened copy verifies current cuts against the explicitly relinked media without writing", async()=>{
    const moved = "D:\\moved\\media.mp4";
    const item = {getProjectItem:()=>({}), getStartTime:()=>({ticks:"0"}), getEndTime:()=>({ticks:String(60n*8467200000n)}),
        getInPoint:()=>({ticks:String(360n*8467200000n)}),getOutPoint:()=>({ticks:String(420n*8467200000n)})};
    const sequence = {guid:"imported",name:"SmartCut",getTimebase:()=>"8467200000",getVideoTrackCount:()=>1,getAudioTrackCount:()=>0,
        getVideoTrack:()=>({getTrackItems:()=>[item]})};
    const project = {path:files.targetPath,getActiveSequence:()=>sequence};
    const ppro = {Project:{getActiveProject:()=>project},ClipProjectItem:{cast:()=>({isOffline:()=>false,getMediaFilePath:()=>moved})}};
    const hand = {...handoff, outputFrames:60, snapshot:{...handoff.snapshot,projectPath:"C:\\original.prproj",sequenceId:"source"}};
    assert.equal((await checkReopened(ppro,hand,files.targetPath,moved)).relinked,true);
    await assert.rejects(()=>checkReopened(ppro,hand,files.targetPath),/路径不匹配/);
    item.getEndTime=()=>({ticks:"0"});
    await assert.rejects(()=>checkReopened(ppro,hand,files.targetPath,moved),/剪点不匹配/);
    project.path=hand.snapshot.projectPath;
    await assert.rejects(()=>checkReopened(ppro,hand,files.targetPath,moved),/副本/);
});
