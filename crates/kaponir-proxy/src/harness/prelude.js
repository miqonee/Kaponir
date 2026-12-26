"use strict";
// Only the embedded modules are loadable. No JS file system, process or networking.
const factories = new Map(), modules = new Map();
function define(name, load) { factories.set(name,load); }
function require(name) {
    if (modules.has(name)) return modules.get(name).exports;
    const module = {exports:{}};
    modules.set(name,module);
    factories.get(name)(module,require);
    return module.exports;
}
define('node:net', m => m.exports = {isIP:ipVersion});
define('node:assert/strict', m => m.exports = {equal(a,b){if (a!==b) throw Error('mismatch')}});
define('node:crypto', m => m.exports = {
    createHash(name){
        if(name!=='sha256') throw Error('hash');
        return {update(text){return {digest(fmt){
            if(fmt!=='hex') throw Error('encoding');
            return sha256(text);
        }}}};
    }
});
class Buffer extends Uint8Array {
    static byteLength(s) { return utf8Length(s.toWellFormed()); }
    static from(s) {
        const encoded=encodeURIComponent(s.toWellFormed());
        const bytes=new Buffer(Buffer.byteLength(s));
        for(let i=0,j=0;i<encoded.length;j++){
            if(encoded[i]==='%'){
                bytes[j]=parseInt(encoded.slice(i+1,i+3),16);
                i+=3;
            }else bytes[j]=encoded.charCodeAt(i++);
        }
        return bytes;
    }
    toString(){
        let text='';
        for(let i=0;i<this.length;i++) text+='%'+this[i].toString(16).padStart(2,'0');
        return decodeURIComponent(text);
    }
    equals(other){return this.length===other.length && this.every((b,i)=>b===other[i]);}
}
