const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const {webcrypto} = require('node:crypto');
const dir = path.join(__dirname, '../belka-0.1.0/static');
const read = f => fs.readFileSync(path.join(dir,f),'utf8');
for (const callerFirst of [true,false]) test((callerFirst?'caller':'callee')+' joins first: live media roster restores both directions using 24k encrypted frames',async()=>{
    const key=await webcrypto.subtle.importKey('raw',new Uint8Array(32).fill(7),{name:'AES-GCM'},false,['encrypt','decrypt']);
    const sockets=new Map(), packets=[];
    const create=(id)=>{
        const captures=[], decoded=[];
        class Socket {
            constructor(){this.bufferedAmount=0;sockets.set(id,this)}
            close(){}
            send(data){
                if(typeof data==='string')return;
                const bytes=new Uint8Array(data);
                const to=Number(new DataView(bytes.buffer).getBigInt64(0));
                packets.push({from:id,to,length:bytes.length});
                new DataView(bytes.buffer).setBigInt64(0,BigInt(id));
                sockets.get(to)?.onmessage({data:bytes.buffer});
            }
        }
        const graph=()=>({connect(other){return other},disconnect(){},gain:{value:1}});
        class Context {
            constructor(){this.state='running';this.destination=graph();this.audioWorklet={addModule:async()=>{}}}
            resume(){this.state='running';return Promise.resolve()}
            suspend(){this.state='suspended';return Promise.resolve()}
            createGain(){return graph()}
            createMediaStreamSource(){return graph()}
            createMediaStreamDestination(){return {...graph(),stream:{}}}
        }
        class Node {
            constructor(context,name){Object.assign(this,graph());this.port={close(){},postMessage(data){decoded.push(new Int16Array(data))}};if(name==='belka-capture')captures.push(this)}
        }
        const peerConnections=new Map(), voicePeers=new Set();
        const context=vm.createContext({
            crypto:webcrypto,TextEncoder,TextDecoder,ArrayBuffer,Uint8Array,Int16Array,DataView,
            performance,console,setTimeout,clearTimeout,rtcConfig:{mediaTransport:'websocket'},
            window:{AudioContext:Context,AudioWorkletNode:Node,addEventListener(){}},
            AudioWorkletNode:Node,WebSocket:Socket,MediaStream:class {},
            location:{origin:'https://example.invalid'},wsConnected:true,myId:id,
            peerConnections,voicePeers,visualTracks:{},screenAudioTrack:null,
            localVoiceStream:{getAudioTracks:()=>[{enabled:true}]},
            mediaSettings:{noise:true},cryptoSession:{},
            conversationKeys:async()=>[{user_id:1},{user_id:2}],
            renderVoiceUi(){},BelkaVoice:{relayMicLevel(){},render(){}},
            connectVoicePeer(other){
                if(peerConnections.has(other))return;
                const p={audio:{},screenAudio:{},videos:{}};
                peerConnections.set(other,p);
                vm.runInContext('BelkaMedia',context).addPeer(other,p);
            },
        });
        vm.runInContext(read('crypto.js')+'\nBelkaCrypto.pairKey=async()=>testKey;',Object.assign(context,{testKey:key}));
        vm.runInContext(read('voice-codec.js'),context);
        const media=vm.runInContext(read('voice-media.js')+'\nBelkaMedia',context);
        media.join(42,'test-ticket');
        sockets.get(id).onmessage({data:'ready'});
        return {captures,decoded,media};
    };
    const early=create(callerFirst?1:2);
    sockets.get(callerFirst?1:2).onmessage({data:'peers:'});
    const late=create(callerFirst?2:1);
    const caller=callerFirst?early:late, callee=callerFirst?late:early;
    // No voice_user_joined or voice_presence control event arrives.
    sockets.get(1).onmessage({data:'peers:2:1'});
    sockets.get(2).onmessage({data:'peers:1:1'});
    await new Promise(resolve=>setTimeout(resolve,10));
    assert.equal(caller.captures.length,1);assert.equal(callee.captures.length,1);
    const frame=Int16Array.from({length:480},(_,i)=> Math.round(6000*Math.sin(i*Math.PI/12)));
    caller.captures[0].port.onmessage({data:frame.buffer});
    callee.captures[0].port.onmessage({data:frame.buffer});
    for(let i=0;i<30 && (!caller.decoded.length || !callee.decoded.length);i++) await new Promise(resolve=>setTimeout(resolve,10));
    assert.equal(packets.length,2);
    for(const packet of packets) assert.equal(packet.length,281);
    for(const side of [caller,callee]){
        assert.equal(side.decoded.length,1);
        assert.equal(side.decoded[0].length,480);
        assert.ok(side.decoded[0].some(v=>Math.abs(v)>3000));
        side.media.stop();
    }
});
