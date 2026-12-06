from pathlib import Path
import re, subprocess

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'checks/storage-location-native/android-review-harness'
OUT.mkdir(exist_ok=True)
BASE = ROOT / 'checks/storage-location-native/android-review-baseline'

def masked(text):
    # Mask strings and comments before finding balanced Rust function bodies.
    pattern = r'//[^\n]*|/\*[\s\S]*?\*/|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])\''
    return re.sub(pattern, lambda m: ' ' * len(m.group()), text)

def functions(text, name):
    mask = masked(text)
    results = []
    for match in re.finditer(r'(?m)^\s*(?:pub )?(?:async )?fn ' + name + r'\(', mask):
        start = mask.rfind('\n', 0, match.end() - len('fn '+name+'(')) + 1
        while start > 0:
            prior = text.rfind('\n', 0, start - 1) + 1
            if not text[prior:start].strip().startswith('#['): break
            start = prior
        opening = mask.index('{', match.end())
        depth, end = 1, opening + 1
        while depth:
            depth += (mask[end] == '{') - (mask[end] == '}')
            end += 1
        results.append(text[start:end].replace('#[tauri::command]\n', ''))
    assert results, name
    return '\n'.join(results)

COMMON = r'''
#![allow(dead_code, unused_imports, non_camel_case_types)]
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::path::{Path, PathBuf};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
macro_rules! mock_warn { ($($arg:tt)*) => {{ let _ = format!($($arg)*); }} }
macro_rules! mock_error { ($($arg:tt)*) => {{ let _ = format!($($arg)*); }} }
mod log { pub(crate) use {mock_warn as warn, mock_error as error}; }
mod storage_location {
    use super::*;
    pub struct DataWriteGuard;
    pub static DENY: AtomicBool = AtomicBool::new(false);
    pub fn data_write_guard() -> Result<DataWriteGuard, String> {
        if DENY.load(Ordering::SeqCst) { Err("denied".into()) } else { Ok(DataWriteGuard) }
    }
    pub fn ensure_data_root(path:&Path)->Result<(),String>{if path.is_dir(){Ok(())}else{Err("unavailable root".into())}}
}
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    struct Noop;
    impl std::task::Wake for Noop { fn wake(self: Arc<Self>) {} }
    let waker = std::task::Waker::from(Arc::new(Noop));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(value) => value,
        _ => panic!("unexpected pending future"),
    }
}
mod tauri { pub mod async_runtime {
    pub fn spawn_blocking<F:FnOnce()->T,T>(f:F)->std::future::Ready<Result<T,String>>{std::future::ready(Ok(f()))}
} }
trait ParIter<T> { fn par_iter(&self) -> std::slice::Iter<'_, T>; }
impl<T> ParIter<T> for Vec<T> { fn par_iter(&self) -> std::slice::Iter<'_, T> { self.iter() } }
mod denoise {
    use super::*;
    #[derive(Clone, Copy)] struct f16(f32);
    impl f16 { const ZERO: Self = Self(0.0); }
    trait Chunks<T> { fn par_chunks(&self, n: usize) -> std::slice::Chunks<'_, T>; fn par_chunks_mut(&mut self, n: usize) -> std::slice::ChunksMut<'_, T>; }
    impl<T> Chunks<T> for Vec<T> {
        fn par_chunks(&self,n:usize)->std::slice::Chunks<'_,T>{self.chunks(n)}
        fn par_chunks_mut(&mut self,n:usize)->std::slice::ChunksMut<'_,T>{self.chunks_mut(n)}
    }
    trait Convert { fn convert_from_f32_slice(&mut self, src: &[f32]); }
    impl Convert for [f16] { fn convert_from_f32_slice(&mut self, src:&[f32]) { for (d,s) in self.iter_mut().zip(src) { *d=f16(*s); } } }
    struct DenoisedBase { key:String, source:String, fingerprint:u64, width:u32, height:u32, data:Vec<f16> }
    #[derive(Default)] struct DenoiseCache { dir:Option<PathBuf>, entries:Vec<Arc<DenoisedBase>>, epoch:u64 }
    impl DenoiseCache { fn insert(&mut self, entry:Arc<DenoisedBase>) { self.entries.push(entry); } }
    static CACHE: LazyLock<Mutex<DenoiseCache>> = LazyLock::new(Default::default);
    fn cache()->MutexGuard<'static,DenoiseCache>{CACHE.lock().unwrap()}
    type Session = ();
    struct DynamicImage;
    struct Image { data: Vec<f32> }
    impl Image { fn dimensions(&self)->(u32,u32){(1,1)} fn as_raw(&self)->&Vec<f32>{&self.data} }
    const BLEND_CHUNK: usize = 3;
    static DISK_FAIL: AtomicBool = AtomicBool::new(true);
    fn run_denoiser(_: &DynamicImage,_:Option<&Session>,_:&(dyn Fn(f32)+Sync))->Result<Image,String>{Ok(Image{data:vec![0.25,0.5,0.75]})}
    fn write_to_disk(_: &DenoisedBase)->Result<(),String>{if DISK_FAIL.load(Ordering::SeqCst){Err("disk full".into())}else{Ok(())}}
    // SOURCE
    #[test] fn cache_initialization_and_disk_failure() {
        let root=std::env::current_dir().unwrap().join("fixture-denoise");
        let _=fs::remove_dir_all(&root); fs::create_dir_all(&root).unwrap();
        let blocker=root.join("file"); fs::write(&blocker,b"block").unwrap();
        initialize_cache_dir(blocker.clone());
        #[cfg(target_os="android")] assert_eq!(cache().dir,Some(blocker.join("ai_denoise")));
        #[cfg(not(target_os="android"))] assert_eq!(cache().dir,None);
        initialize_cache_dir(root.clone()); assert_eq!(cache().dir,Some(root.join("ai_denoise")));
        let result=denoise_into_cache(&DynamicImage,None,"key".into(),"source".into(),7,&|_|{});
        #[cfg(target_os="android")] { assert!(result.is_ok()); assert_eq!(cache().entries.len(),1); assert_eq!(cache().epoch,1); }
        #[cfg(not(target_os="android"))] { assert_eq!(result.unwrap_err(),"Failed to persist AI denoise cache: disk full"); assert!(cache().entries.is_empty()); assert_eq!(cache().epoch,0); }
        DISK_FAIL.store(false,Ordering::SeqCst);
        assert!(denoise_into_cache(&DynamicImage,None,"key2".into(),"source".into(),8,&|_|{}).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
mod tagging {
    use super::*;
    #[derive(Clone)] pub struct AppHandle;
    #[derive(Clone,Default)] pub(crate) struct ImageMetadata { tags:Option<Vec<String>>,pub(crate) adjustments:bool }
    static TOUCHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn modify_tags_for_path(path:&str,_:&AppHandle,f:impl Fn(&mut Vec<String>))->Result<(),String>{
        TOUCHED.lock().unwrap().push(path.into()); let mut tags=vec!["tag".into()]; f(&mut tags);
        if path.contains("bad") {Err("write failed".into())} else {Ok(())}
    }
    #[derive(Default)] struct Settings { enable_xmp_sync:Option<bool>,create_xmp_if_missing:Option<bool> }
    fn rrdata_source_path(path:&Path)->Option<PathBuf>{Some(path.with_extension("raw"))}
    static SYNCED: AtomicUsize = AtomicUsize::new(0);
    fn sync_xmp_for_rrdata(_: &Path,_:&ImageMetadata,_:bool,_:bool){SYNCED.fetch_add(1,Ordering::SeqCst);}
    struct WalkDir { path:PathBuf }
    struct Entry { path:PathBuf }
    impl Entry { fn path(&self)->&Path{&self.path} }
    impl WalkDir {
        fn new(path:&str)->Self{Self{path:path.into()}}
        fn into_iter(self)->std::vec::IntoIter<Result<Entry,()>>{
            let mut paths:Vec<_>=fs::read_dir(self.path).unwrap().map(|e|e.unwrap().path()).collect(); paths.sort();
            paths.into_iter().map(|path|Ok(Entry{path})).collect::<Vec<_>>().into_iter()
        }
    }
    pub mod exif_processing {
        use super::*;
        pub(crate) fn load_sidecar(path: &Path)->ImageMetadata{ImageMetadata{tags:Some(vec!["tag".into()]),adjustments:path.to_string_lossy().contains("work")}}
        pub(super) fn update_sidecar(path:&Path,_:&Path,f:impl FnOnce(&mut ImageMetadata))->Result<ImageMetadata,String>{
            TOUCHED.lock().unwrap().push(path.to_string_lossy().into());
            let mut metadata=load_sidecar(path); f(&mut metadata);
            if path.to_string_lossy().contains("bad") {Err("write failed".into())}else{Ok(metadata)}
        }
    }
    // SOURCE
    #[test] fn bulk_tag_failure_policy() {
        let paths=vec!["a-bad".into(),"b-good".into(),"c-good".into()];
        let added=add_tag_for_paths(paths.clone(),"tag".into(),AppHandle);
        #[cfg(target_os="android")] { assert!(added.is_ok()); assert_eq!(*TOUCHED.lock().unwrap(),paths); }
        #[cfg(not(target_os="android"))] { assert!(added.unwrap_err().contains("Failed to add tag")); assert_eq!(TOUCHED.lock().unwrap().len(),1); }
        TOUCHED.lock().unwrap().clear();
        let removed=remove_tag_for_paths(paths.clone(),"tag".into(),AppHandle);
        #[cfg(target_os="android")] { assert!(removed.is_ok()); assert_eq!(*TOUCHED.lock().unwrap(),paths); }
        #[cfg(not(target_os="android"))] { assert!(removed.unwrap_err().contains("Failed to remove tag")); assert_eq!(TOUCHED.lock().unwrap().len(),1); }
    }
    #[test] fn recursive_tag_failure_policy() {
        let root=std::env::current_dir().unwrap().join("fixture-tags");
        let _=fs::remove_dir_all(&root); fs::create_dir_all(&root).unwrap();
        for name in ["a-bad.rrdata","b-good.rrdata","c-good.rrdata"]{fs::write(root.join(name),b"fixture").unwrap();}
        let result=retain_tags_under(root.to_str().unwrap(),&AppHandle,|_|false);
        #[cfg(target_os="android")] { assert_eq!(result.unwrap(),2); assert_eq!(SYNCED.load(Ordering::SeqCst),2); }
        #[cfg(not(target_os="android"))] { assert!(result.unwrap_err().contains("Failed to update tags")); assert_eq!(SYNCED.load(Ordering::SeqCst),0); }
        fs::remove_dir_all(root).unwrap();
    }
}
fn load_settings(_:tagging::AppHandle)->Result<tagging::Settings,String>{Ok(tagging::Settings{enable_xmp_sync:Some(true),create_xmp_if_missing:Some(false)})}
use tagging::exif_processing;
mod jobs {
    use super::*;
    pub struct AppHandle;
    #[derive(Default)] struct Status { current:Option<Current>,queued:usize,completed:usize,paused:bool,failed:Vec<FailedAiJob> }
    struct Current { path:String }
    struct FailedAiJob { path:String,error:String }
    #[derive(Default)] struct Queue {
        #[cfg(not(target_os="android"))] write_guard:Option<Arc<storage_location::DataWriteGuard>>,
        pending:VecDeque<String>,reserved:HashSet<String>,deferred:HashSet<String>,processing:Option<String>,requeue_processing:bool,attempts:HashMap<String,u32>,status:Status,persists:usize,
    }
    impl Queue {
        fn admit(&mut self)->Result<(),String>{
            #[cfg(not(target_os="android"))] if self.write_guard.is_none(){self.write_guard=Some(Arc::new(storage_location::data_write_guard()?));}
            Ok(())
        }
        fn release_admission_if_idle(&mut self){}
        fn persist(&mut self){self.persists+=1;}
    }
    struct Jobs { queue:Mutex<Queue>,interrupt_generation:AtomicU64,wake:std::sync::Condvar }
    static JOBS:LazyLock<Jobs>=LazyLock::new(||Jobs{queue:Mutex::new(Queue::default()),interrupt_generation:AtomicU64::new(0),wake:std::sync::Condvar::new()});
    fn queue()->MutexGuard<'static,Queue>{JOBS.queue.lock().unwrap()}
    fn open_image_path(_:&AppHandle)->Option<String>{None}
    fn parse_virtual_path(path:&str)->(PathBuf,PathBuf){(path.into(),path.into())}
    fn source_id_for(_:&str)->Option<String>{Some("source".into())}
    fn has_pending_jobs(adjustments:&bool,_:&str,_:&str)->bool{*adjustments}
    fn emit_status(_:&AppHandle,q:&mut Queue){q.status.queued=q.pending.len();}
    fn emit_pending_change(_:&AppHandle,_:&[String],_:&[String],_:bool){}
    enum Outcome { Finished,Interrupted,Deferred }
    const MAX_ATTEMPTS:u32=3;
    // SOURCE
    #[test] fn queue_commands_and_missing_finish() {
        *queue()=Queue::default();
        let _:UNIT=block_on(pause_ai_jobs(AppHandle));
        assert_eq!(queue().persists,0);
        enqueue(&AppHandle,&["one".into(),"two".into()],false);
        let _:UNIT=block_on(pause_ai_jobs(AppHandle)); assert!(queue().status.paused);
        let _:UNIT=block_on(resume_ai_jobs(AppHandle)); assert!(!queue().status.paused);
        let before=queue().persists;
        finish_path(&AppHandle,"missing",Ok(Outcome::Finished));
        #[cfg(target_os="android")] assert_eq!(queue().persists,before);
        #[cfg(not(target_os="android"))] assert_eq!(queue().persists,before+1);
        let _:UNIT=block_on(discard_ai_jobs(AppHandle)); assert!(queue().pending.is_empty());
        queue().status.failed.push(FailedAiJob{path:"retry".into(),error:"failure".into()});
        let _:UNIT=block_on(retry_failed_ai_jobs(AppHandle));
        assert!(queue().status.failed.is_empty()); assert_eq!(queue().pending.front().unwrap(),"retry");
        *queue()=Queue::default();
        let result:Result<(),String>=block_on(queue_ai_jobs(vec!["has-work".into(),"resolved".into()],AppHandle));
        assert!(result.is_ok());assert_eq!(queue().pending.iter().cloned().collect::<Vec<_>>(),vec!["has-work"]);
    }
    #[cfg(target_os="android")]
    #[test] fn discard_interrupts_before_waiting_for_queue_lock() {
        let locked=queue(); let before=JOBS.interrupt_generation.load(Ordering::SeqCst);
        let thread=std::thread::spawn(||block_on(discard_ai_jobs(AppHandle)));
        let start=std::time::Instant::now();
        while JOBS.interrupt_generation.load(Ordering::SeqCst)==before && start.elapsed()<std::time::Duration::from_secs(2){std::thread::yield_now();}
        let interrupted=JOBS.interrupt_generation.load(Ordering::SeqCst)>before;
        drop(locked); thread.join().unwrap(); assert!(interrupted);
    }
    #[cfg(target_os="android")] type UNIT=();
    #[cfg(not(target_os="android"))] type UNIT=Result<(),String>;
}
mod ai_denoise { pub fn is_generating(_: &str)->bool{false} }
mod indexing {
    use super::*;
    struct AppHandle;
    static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LOAD_FAIL: AtomicBool = AtomicBool::new(false);
    static GENERATE_FAIL: AtomicBool = AtomicBool::new(false);
    static SAVE_FAIL: AtomicBool = AtomicBool::new(false);
    impl AppHandle { fn emit(&self,event:&str,_:String)->Result<(),String>{EVENTS.lock().unwrap().push(event.into());Ok(())} }
    struct Models { model:(),tokenizer:() }
    struct Metadata { tags:Option<Vec<String>> }
    mod file_management {
        use super::*;
        pub fn get_cached_or_generate_thumbnail_image(_:&str,_:&AppHandle,_:Option<&()>)->Result<(),String>{if LOAD_FAIL.load(Ordering::SeqCst){Err("load failure".into())}else{Ok(())}}
    }
    fn generate_tags_with_clip(_:&(),_:&(),_:&(),_:Option<Vec<String>>,_:usize)->Result<Vec<String>,String>{if GENERATE_FAIL.load(Ordering::SeqCst){Err("generate failure".into())}else{Ok(vec!["ai".into()])}}
    mod exif_processing {
        use super::*;
        pub fn update_sidecar(_:&Path,_:&Path,f:impl FnOnce(&mut Metadata))->Result<(),String>{let mut metadata=Metadata{tags:None};f(&mut metadata);if SAVE_FAIL.load(Ordering::SeqCst){Err("save failure".into())}else{Ok(())}}
    }
    fn index_one() {
        let path_str="image".to_string(); let app_handle_inner=AppHandle; let gpu_context_inner:Option<()>=None;
        let clip_models_inner=Models{model:(),tokenizer:()}; let tags_inner=Arc::new(None); let ai_tag_count=10;
        let source_path=PathBuf::from("source");let sidecar_path=PathBuf::from("sidecar");
        // INDEX_SOURCE
    }
    #[test] fn indexing_failure_events() {
        for failure in [&LOAD_FAIL,&GENERATE_FAIL,&SAVE_FAIL] {
            EVENTS.lock().unwrap().clear(); failure.store(true,Ordering::SeqCst); index_one(); failure.store(false,Ordering::SeqCst);
            #[cfg(target_os="android")] assert!(EVENTS.lock().unwrap().is_empty());
            #[cfg(not(target_os="android"))] assert_eq!(*EVENTS.lock().unwrap(),vec!["indexing-error"]);
        }
    }
}
mod worker {
    use super::*;
    struct AppHandle { dir:Result<PathBuf,String> }
    impl AppHandle { fn path(&self)->&Self{self} fn app_data_dir(&self)->Result<PathBuf,String>{self.dir.clone()} }
    #[derive(Default)] struct Journal { pending:Vec<String>,paused:bool }
    #[derive(Default)] struct Queue { journal_path:Option<PathBuf>,pending:Vec<String>,status:Status }
    #[derive(Default)] struct Status { paused:bool }
    impl Queue { fn admit(&mut self)->Result<(),String>{Ok(())} fn release_admission_if_idle(&mut self){} }
    static QUEUE:LazyLock<Mutex<Queue>>=LazyLock::new(Default::default);
    fn queue()->MutexGuard<'static,Queue>{QUEUE.lock().unwrap()}
    mod serde_json { pub fn from_slice<T>(_:&[u8])->Result<T,()>{Err(())} }
    const JOURNAL_FILE:&str="jobs.json";
    fn would_spawn_worker(app_handle:AppHandle)->bool {
        // WORKER_SOURCE
        true
    }
    #[test] fn startup_directory_failure_policy() {
        let root=std::env::current_dir().unwrap().join("fixture-worker");
        let _=fs::remove_dir_all(&root);fs::create_dir_all(&root).unwrap();
        let blocker=root.join("file");fs::write(&blocker,b"block").unwrap();
        let failed_dir=blocker.join("child");
        let missing_path=would_spawn_worker(AppHandle{dir:Err("path failure".into())});
        let failed_mkdir=would_spawn_worker(AppHandle{dir:Ok(failed_dir.clone())});
        #[cfg(target_os="android")] {assert!(missing_path);assert!(failed_mkdir);assert_eq!(queue().journal_path,Some(failed_dir.join(JOURNAL_FILE)));}
        #[cfg(not(target_os="android"))] {assert!(!missing_path);assert!(!failed_mkdir);assert_eq!(queue().journal_path,None);}
        assert!(would_spawn_worker(AppHandle{dir:Ok(root.clone())}));
        assert_eq!(queue().journal_path,Some(root.join(JOURNAL_FILE)));
        fs::remove_dir_all(root).unwrap();
    }
}
'''
# Rust privacy for root settings stub.
COMMON=COMMON.replace('struct Settings { enable_xmp_sync:Option<bool>,create_xmp_if_missing:Option<bool> }',
                      'pub(crate) struct Settings { pub(crate) enable_xmp_sync:Option<bool>,pub(crate) create_xmp_if_missing:Option<bool> }')
sets={
 'head':lambda n:(BASE/(n+'.head')).read_text(),
 'before':lambda n:(BASE/n).read_text(),
 'after':lambda n:(ROOT/'src-tauri/src'/n).read_text(),
}
for version,read in sets.items():
    denoise=read('ai_denoise.rs'); tags=read('tagging.rs'); jobs=read('ai_jobs.rs')
    source=COMMON
    for text,names in [(denoise,['initialize_cache_dir','denoise_into_cache']),
                       (tags,['add_tag_for_paths','remove_tag_for_paths','retain_tags_under']),
                       (jobs,['enqueue','pause_ai_jobs','resume_ai_jobs','discard_ai_jobs','retry_failed_ai_jobs','queue_ai_jobs','finish_path'])]:
        snippets='\n'.join(functions(text,name) for name in names)
        if 'fn try_enqueue(' in text: snippets+='\n'+functions(text,'try_enqueue')
        source=source.replace('// SOURCE',snippets,1)
    index_start=tags.index('match file_management::get_cached_or_generate_thumbnail_image(')
    index_end=tags.index('let mut count =',index_start)
    source=source.replace('// INDEX_SOURCE',tags[index_start:index_end].replace('crate::exif_processing::','exif_processing::'))
    startup=functions(jobs,'start_worker')
    startup=startup[startup.index('{')+1:startup.index('std::thread::spawn(move ||')]
    source=source.replace('// WORKER_SOURCE',startup.replace('return;','return false;'))
    (OUT/(version+'.rs')).write_text(source)

for version,android in [('head',True),('after',True),('before',False),('after',False)]:
    label=version+('-android' if android else '-desktop')
    command=['rustc','--edition=2024','--test',str(OUT/(version+'.rs')),'-o',str(OUT/label)]
    if android: command+=['--cfg','target_os="android"','-Aexplicit_builtin_cfgs_in_flags']
    built=subprocess.run(command,text=True,capture_output=True)
    (OUT/(label+'-build.log')).write_text(built.stdout+built.stderr)
    if built.returncode: print(built.stderr); raise SystemExit(built.returncode)
    result=subprocess.run([str(OUT/label),'--test-threads=1'],cwd=OUT,text=True,capture_output=True)
    (OUT/(label+'-results.log')).write_text(result.stdout+result.stderr)
    print(label+':\n'+result.stdout)
    if result.returncode: print(result.stderr); raise SystemExit(result.returncode)
