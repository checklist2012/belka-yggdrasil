const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const dir = path.join(__dirname, '../belka-0.1.0/static');
const codec = vm.runInNewContext(fs.readFileSync(path.join(dir,'voice-codec.js'),'utf8')+'\nBelkaVoiceCodec');
for (const kind of [0,3]) test('compact audio wire kind '+kind, () => {
    const pcm = Int16Array.from({length:480}, (_,i)=> Math.round(Math.sin(i*2*Math.PI*440/24000)*8000));
    const packet=codec.encode(pcm.buffer,kind);
    assert.equal(packet.byteLength,244);
    if(kind===0) { const narrow=codec.encode(pcm.buffer,kind,false); assert.equal(narrow.byteLength,124); assert.equal(codec.decode(narrow,kind).byteLength,960); }
    const decoded=new Int16Array(codec.decode(packet,kind));
    assert.equal(decoded.length,480);
    const rmse=Math.sqrt(pcm.reduce((sum,v,i)=>sum+(v-decoded[i])**2,0)/480);
    assert.ok(rmse<1300,'RMSE '+rmse);
    const zero=codec.encode(new Int16Array(480).buffer,kind);
    assert.ok(new Int16Array(codec.decode(zero,kind)).every(v=>Math.abs(v)<10));
    assert.equal(codec.decode(new ArrayBuffer(960),kind),null);
    const bad=new Uint8Array(packet);bad[2]=89;
    assert.equal(codec.decode(bad.buffer,kind),null);
});
test('composer immediately empties, preserves new typing on success and restores on failure',async()=>{
    const source=fs.readFileSync(path.join(dir,'app.js'),'utf8');
    const fn=source.slice(source.indexOf('async function sendMessage()'),source.indexOf("\n$('#reply-cancel').onclick"));
    let resolve,reject;
    const input={value:'first'};
    const ctx={activeConversationId:1,textMuteUntil:0,cryptoSession:{},sending:new Set(),replyingTo:null,
        document:{documentElement:{dataset:{messageLimit:500}}},
        $: id=>id==='#message-input'?input:{classList:{add(){},remove(){}},textContent:''},
        updateComposer(){},appendLiveMessage(){},markActiveConversationRead(){},
        postEncryptedMessage:()=>new Promise((yes,no)=>{resolve=yes;reject=no;})};
    vm.createContext(ctx);vm.runInContext(fn,ctx);
    let sending=ctx.sendMessage();
    assert.equal(input.value,'');
    input.value='next'; resolve({}); await sending;
    assert.equal(input.value,'next');
    sending=ctx.sendMessage();assert.equal(input.value,'');
    input.value='later'; reject(new Error('offline')); await sending;
    assert.equal(input.value,'next later');
});
