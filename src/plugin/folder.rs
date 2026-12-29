//! Read-only user grants. Paths never cross the JS boundary. A grant lives
//! for one runtime and is available only after the user selects a folder.
use std::{io::Read, path::PathBuf, sync::{Arc,Mutex}};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;

#[derive(Clone,Default)]
pub struct Grant(Arc<Mutex<Option<PathBuf>>>);

impl Grant {
    pub fn run(&self,id:&str,op:&str,name:&str)->Result<String,String> {
        match op {
            "choose"=>{
                let Ok(mut root)=self.0.try_lock() else {return Err("picker busy".into())};
                *root=None;
                let label=if crate::lang::zh(){format!("允许插件 {id} 在本次运行期间读取所选目录中的文件")}else{format!("Allow {id} to read files in this folder for this session")};
                let pick=||->windows::core::Result<PathBuf>{
                    unsafe {
                        let dialog:IFileOpenDialog=CoCreateInstance(&FileOpenDialog,None,CLSCTX_ALL)?;
                        dialog.SetOptions(FOS_FORCEFILESYSTEM|FOS_PICKFOLDERS|FOS_NODEREFERENCELINKS|FOS_DONTADDTORECENT)?;
                        dialog.SetTitle(&windows::core::HSTRING::from(label))?;
                        dialog.Show(None)?;
                        let raw=dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
                        let value=raw.to_string();
                        CoTaskMemFree(Some(raw.0 as _));
                        Ok(PathBuf::from(value.unwrap_or_default()))
                    }
                };
                unsafe {CoInitializeEx(None,COINIT_APARTMENTTHREADED).ok().map_err(|e|e.to_string())?;}
                let result=pick();
                unsafe {CoUninitialize();}
                *root=result.ok().filter(|p|p.is_absolute() && p.is_dir());
                Ok(root.is_some().to_string())
            }
            "revoke"=>{*self.0.try_lock().map_err(|_|"picker busy")?=None;Ok("true".into())}
            "list"|"read"=>{
                let root=self.0.try_lock().map_err(|_|"picker busy")?.clone().ok_or("no folder selected")?;
                if op=="list" {
                    let files=root.read_dir().map_err(|e|e.to_string())?.take(4096).flatten()
                        .filter(|e|e.file_type().is_ok_and(|t|t.is_file()))
                        .filter_map(|e|e.file_name().into_string().ok()).filter(|s|crate::jshost::plain(s)).take(512).collect::<Vec<_>>();
                    return Ok(serde_json::json!(files).to_string())
                }
                if !crate::jshost::plain(name){return Err("invalid file".into());}
                use std::os::windows::fs::{OpenOptionsExt,MetadataExt};
                let f=std::fs::OpenOptions::new().read(true).custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0)
                    .open(root.join(name)).map_err(|e|e.to_string())?;
                let meta=f.metadata().map_err(|e|e.to_string())?;
                if !meta.is_file() || meta.file_attributes()&0x400!=0 || meta.len()>1048576 {return Err("file type or size".into());}
                let mut s=String::new();
                f.take(1048577).read_to_string(&mut s).map_err(|e|e.to_string())?;
                if s.len()>1048576 {return Err("file too large".into());}
                Ok(s)
            }
            _=>Err("unknown folder action".into())
        }
    }
}

#[test]
fn grants_are_per_runtime_and_expire() {
    let a=Grant::default();
    let b=Grant::default();
    assert!(a.run("a","read","Cargo.toml").is_err());
    *a.0.lock().unwrap()=Some(std::env::current_dir().unwrap());
    assert!(a.run("a","read","Cargo.toml").unwrap().contains("deskglaze"));
    assert!(a.run("a","read","../Cargo.toml").is_err());
    assert!(b.run("b","list","").is_err());
    a.run("a","revoke","").unwrap();
    assert!(a.run("a","list","").is_err());
}
