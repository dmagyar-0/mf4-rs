use mf4_rs::*;
use std::path::Path;
fn u(b:&[u8],a:usize)->u64{u64::from_le_bytes(b[a..a+8].try_into().unwrap())}
fn p(b:&mut [u8],a:usize,v:u64){b[a..a+8].copy_from_slice(&v.to_le_bytes())}
fn finds(b:&[u8],id:&[u8])->Vec<usize>{(0..b.len()-4).step_by(8).filter(|&i|&b[i..i+4]==id).collect()}
fn show<T:std::fmt::Debug>(r:Result<T,MdfError>)->String{let s=match r{Ok(v)=>format!("OK {v:?}"),Err(e)=>format!("ERR {e:?}")};s.chars().take(230).collect()}
fn all(tag:&str,b:&[u8],ch:&str,d:&Path){
  println!("== {tag}");
  let i=d.join("in.mf4");let c=d.join("cut.mf4");let m=d.join("mrg.mf4");let o=d.join("col.mf4");
  for f in [&c,&m,&o]{let _=std::fs::remove_file(f);}
  std::fs::write(&i,b).unwrap(); let (i,c,m,o)=(i.to_str().unwrap(),c.to_str().unwrap(),m.to_str().unwrap(),o.to_str().unwrap());
  let v=|f:&str|show(Mdf::from_file(f).and_then(|x|x.read(ch,None)).map(|s|(s.unit,s.values)));
  println!(" Mdf      {}",v(i));
  println!(" MdfIndex {}",show(MdfIndex::from_file(i).and_then(|x|x.read(ch,None)).map(|s|(s.unit,s.values))));
  let r=cut::cut_mdf_by_time(i,c,-1.0,1e9); println!(" cut      {}",show(r)); if Path::new(c).exists(){println!("   read   {}",v(c));}
  let r=merge::merge_files(m,i,i); println!(" merge    {}",show(r)); if Path::new(m).exists(){println!("   read   {}",v(m));}
  let r=to_column_oriented(i,o,&Default::default()).map(|_|()); println!(" column   {}",show(r)); if Path::new(o).exists(){println!("   read   {}",v(o));}
}
fn main(){
  let d=std::path::PathBuf::from(std::env::args().nth(1).unwrap());
  let f=d.join("w.mf4");
  let mut w=MdfWriter::new(f.to_str().unwrap()).unwrap(); w.init_mdf_file().unwrap();
  let g=w.add_channel_group(Some("G")).unwrap(); w.add_time_channel(&g,"t").unwrap();
  let s=w.add_int_channel(&g,"S").unwrap(); 
  w.add_value_to_text_conversion(&s,&[(1,"one"),(2,"two")],"other").unwrap();
  w.start_data_block(&g).unwrap();
  for k in 0..4u64{w.write_record(&g,&[DecodedValue::Float(k as f64),DecodedValue::UnsignedInteger(k)]).unwrap();}
  w.finish_data_block(&g).unwrap(); w.finalize().unwrap();
  let b=std::fs::read(&f).unwrap();
  all("baseline",&b,"S",&d);
  let cc=finds(&b,b"##CC")[0]; let nl=u(&b,cc+16) as usize; let last=cc+24+(nl-1)*8;
  let mut x=b.clone(); p(&mut x,last,cc as u64); all("default ref -> itself (cycle)",&x,"S",&d);
  let mut x=b.clone(); p(&mut x,last,1<<40); all("default ref outside file",&x,"S",&d);
  let cns=finds(&b,b"##CN"); let cn=cns[1];
  let mut x=b.clone(); p(&mut x,cn+24+6*8,1<<40); all("unit link outside file",&x,"S",&d);
  let mut x=b.clone(); p(&mut x,cn+24+3*8,1<<40); all("source link outside file",&x,"S",&d);
  let mut x=b.clone(); p(&mut x,cn+24+4*8,1<<40); all("conversion link outside file",&x,"S",&d);
  let mut x=b.clone(); p(&mut x,cn+24+4*8,u(&b,cn+24+16)); all("conversion link -> ##TX",&x,"S",&d);

  // old short linear ##CC (no physical range), as older mf4-rs wrote
  let mut w=MdfWriter::new(f.to_str().unwrap()).unwrap(); w.init_mdf_file().unwrap();
  let g=w.add_channel_group(Some("G")).unwrap(); w.add_time_channel(&g,"t").unwrap();
  let s=w.add_int_channel(&g,"S").unwrap(); w.add_linear_conversion(&s,5.0,2.0).unwrap();
  let v=w.add_string_channel(&g,"V").unwrap(); let _=v;
  w.start_data_block(&g).unwrap();
  for k in 0..4u64{w.write_record(&g,&[DecodedValue::Float(k as f64),DecodedValue::UnsignedInteger(k),DecodedValue::String(format!("text{k}"))]).unwrap();}
  w.finish_data_block(&g).unwrap(); w.finalize().unwrap();
  let b=std::fs::read(&f).unwrap();
  let cc=finds(&b,b"##CC")[0]; let nl=u(&b,cc+16) as usize; let dat=cc+24+nl*8; let len=u(&b,cc+8) as usize;
  println!("cc len {len} links {nl}");
  let mut x=b.clone(); let at=x.len(); let mut blk=b[cc..cc+len].to_vec(); blk.drain(dat-cc+8..dat-cc+24); let l=blk.len() as u64; p(&mut blk,8,l); x.extend(&blk); while x.len()%8!=0{x.push(0)}
  let cn=finds(&b,b"##CN")[1]; p(&mut x,cn+24+4*8,at as u64); all("short linear CC",&x,"S",&d);
  let mut x=b.clone(); p(&mut x,cn+24+4*8,1<<40); all("LINEAR conversion link outside file",&x,"S",&d);
  // deep chain
  for n in [30usize,70]{ let mut x=b.clone(); let mut prev=0u64;
    for _ in 0..n{ let at=x.len() as u64; let mut c=vec![]; c.extend(b"##CC\0\0\0\0"); let ln=24+5*8+24u64; c.extend(ln.to_le_bytes()); c.extend(5u64.to_le_bytes()); for l in [0,0,0,0,prev]{c.extend(l.to_le_bytes())} c.extend([7u8,0,0,0,1,0,0,0]); c.extend([0u8;16]); x.extend(c); prev=at; }
    p(&mut x,cn+24+4*8,prev); all(&format!("chain of {n} value-to-text"),&x,"S",&d); }
  // VLSD ##DL offsets
  let sdcn=finds(&b,b"##CN")[2]; let sd=u(&b,sdcn+24+5*8) as usize; println!("sd id {:?}",std::str::from_utf8(&b[sd..sd+4]));
  let body=b[sd+24..sd+u(&b,sd+8) as usize].to_vec(); let e=4+u32::from_le_bytes(body[..4].try_into().unwrap()) as usize; println!("entry {e} body {}",body.len());
  let cut=e*2;
  for (tag,flag,off) in [("right offsets",0u8,cut as u64),("wrong offset",0,cut as u64+8),("equal-length flag, wrong length",1,cut as u64+8)]{
    let mut x=b.clone(); let mut at=[0u64;2];
    for (k,part) in [&body[..cut],&body[cut..]].into_iter().enumerate(){ while x.len()%8!=0{x.push(0)} at[k]=x.len() as u64; x.extend(b"##SD\0\0\0\0"); x.extend((24+part.len() as u64).to_le_bytes()); x.extend(0u64.to_le_bytes()); x.extend(part);} 
    while x.len()%8!=0{x.push(0)} let dl=x.len() as u64; let n=if flag==1{8}else{16u64}; x.extend(b"##DL\0\0\0\0"); x.extend((24+24+8+n).to_le_bytes()); x.extend(3u64.to_le_bytes()); for l in [0,at[0],at[1]]{x.extend(l.to_le_bytes())} x.extend([flag,0,0,0,2,0,0,0]); if flag==0{x.extend(0u64.to_le_bytes());} x.extend(off.to_le_bytes());
    p(&mut x,sdcn+24+5*8,dl); all(&format!("VLSD ##DL {tag}"),&x,"V",&d);
  }

  { let mut x=b.clone(); let dt=finds(&b,b"##DT")[0]; let rs=(u(&b,dt+8) as usize-24)/4; println!("record {rs}");
    for k in 2..4{ let a=dt+24+k*rs+rs-8; let o=u(&x,a); p(&mut x,a,o+e as u64);} // records follow the declared starts
    let mut at=[0u64;2];
    for (k,part) in [&body[..cut],&body[cut..]].into_iter().enumerate(){ while x.len()%8!=0{x.push(0)} at[k]=x.len() as u64; x.extend(b"##SD\0\0\0\0"); x.extend((24+part.len() as u64).to_le_bytes()); x.extend(0u64.to_le_bytes()); x.extend(part);} 
    while x.len()%8!=0{x.push(0)} let dl=x.len() as u64; x.extend(b"##DL\0\0\0\0"); x.extend((24+24+8+16u64).to_le_bytes()); x.extend(3u64.to_le_bytes()); for l in [0,at[0],at[1]]{x.extend(l.to_le_bytes())} x.extend([0,0,0,0,2,0,0,0]); x.extend(0u64.to_le_bytes()); x.extend((cut as u64+e as u64).to_le_bytes());
    p(&mut x,sdcn+24+5*8,dl);
    // only records 0..3 so nothing runs past the end: record 3 repeats record 2
    let a=dt+24+3*rs+rs-8; let o=u(&x,a-rs); p(&mut x,a,o);
    all("VLSD gap, records use declared offsets (expect text0,text1,text2,text2)",&x,"V",&d); }

  { // mutual inverses: S's ##CC A (inverse B), B (inverse A)
    let mut x=b.clone(); let at=x.len() as u64; x.extend(b[cc..cc+len].to_vec()); p(&mut x,at as usize+24+3*8,cc as u64); p(&mut x,cc+24+3*8,at);
    all("mutual cc_cc_inverse",&x,"S",&d);
    let c=std::fs::read(d.join("cut.mf4")).unwrap(); for q in finds(&c,b"##CC"){println!("   cut ##CC at {q} inverse {}",u(&c,q+48));}
  }
}
