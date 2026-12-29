//! Small binding for the NeuTTS 2.0.1 C ABI. All handles belong to one worker;
//! no pointers, borrowed PCM or callbacks may outlive a native invocation.
use crate::models::{BACKBONE, DECODER};
use anyhow::{Result, ensure};
use libloading::Library;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
    ptr,
};

type Handle = *mut c_void;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(*const f32, usize, Handle) -> c_int;

#[repr(C)]
struct Options {
    n_threads: c_int,
    data_dir: Text,
    neural_engine: c_int,
    telemetry: c_int,
    reserved: [c_int; 4],
}

macro_rules! functions {
    ($($name:ident($($arg:ty),*) $(-> $result:ty)?;)+) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $result)?,)+
            _library: Library,
        }
        impl Api {
            unsafe fn load(lib: Library) -> Result<Self> {
                Ok(Self {
                    $($name: unsafe { *lib.get(concat!("neutts_", stringify!($name)).as_bytes())? },)+
                    _library: lib,
                })
            }
        }
    }
}

functions! {
    version() -> Text;
    options_default() -> Options;
    model_open(Text, Text, *const Options, *mut Handle) -> c_int;
    model_close(Handle);
    supports_language(Handle, Text) -> c_int;
    voice_open(Handle, Text, Text, Text, *mut Handle) -> c_int;
    voice_close(Handle);
    voice_create(Handle, Text, *const f32, usize, c_int, Text, Text, Text) -> c_int;
    synthesize_stream(Handle, Handle, Text, Text, u64, Callback, Handle, *mut Handle) -> c_int;
    audio_cut_short(Handle) -> c_int;
    audio_samples(Handle, *mut usize) -> *const f32;
    audio_free(Handle);
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Voice {
    pub language: String,
    #[serde(skip_serializing)]
    transcript: String,
}
pub type Voices = BTreeMap<String, Voice>;

pub struct Model {
    api: Api,
    model: Handle,
    voices: BTreeMap<String, Handle>,
    _data: CString,
}

impl Drop for Model {
    fn drop(&mut self) {
        unsafe {
            for v in self.voices.values() {
                (self.api.voice_close)(*v);
            }
            (self.api.model_close)(self.model);
        }
    }
}

struct Buffer<'a>(&'a Api, Handle);
impl Drop for Buffer<'_> {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe {
                (self.0.audio_free)(self.1);
            }
        }
    }
}

// The C API calls back synchronously on the calling thread. Don't unwind over C.
unsafe extern "C" fn progress(_: *const f32, _: usize, user: Handle) -> c_int {
    let cancel = unsafe { &*user.cast::<&dyn Fn() -> bool>() };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| !cancel())).unwrap_or(false) as c_int
}

impl Model {
    pub fn create(
        &mut self,
        encoder: &Path,
        sample: &[f32],
        rate: i32,
        meta: &crate::voices::Custom,
        target: &Path,
    ) -> Result<()> {
        let status = unsafe {
            (self.api.voice_create)(
                self.model,
                CString::new(encoder.as_os_str().as_encoded_bytes())?.as_ptr(),
                sample.as_ptr(),
                sample.len(),
                rate,
                CString::new(meta.transcript.as_str())?.as_ptr(),
                CString::new(meta.language.as_str())?.as_ptr(),
                CString::new(target.as_os_str().as_encoded_bytes())?.as_ptr(),
            )
        };
        ensure!(status == 0, "voice encoder rejected the recording");
        Ok(())
    }

    pub fn load_custom(&mut self, file: &Path, meta: &crate::voices::Custom) -> Result<()> {
        let mut handle = ptr::null_mut();
        let status = unsafe {
            (self.api.voice_open)(
                self.model,
                CString::new(file.as_os_str().as_encoded_bytes())?.as_ptr(),
                CString::new(meta.transcript.as_str())?.as_ptr(),
                CString::new(meta.language.as_str())?.as_ptr(),
                &mut handle,
            )
        };
        ensure!(status == 0 && !handle.is_null(), "custom voice unavailable");
        self.voices.insert(meta.id.clone(), handle);
        Ok(())
    }

    pub fn unload_custom(&mut self, id: &str) {
        if let Some(v) = self.voices.remove(id) {
            unsafe {
                (self.api.voice_close)(v);
            }
        }
    }

    pub fn open(
        runtime: &Path,
        dir: &Path,
        threads: i32,
        langs: &[String],
    ) -> Result<(Self, Voices)> {
        #[cfg(target_arch = "x86_64")]
        ensure!(std::is_x86_feature_detected!("avx2"), "CPU requires AVX2");
        let path = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes());
        let lib = runtime.join(libloading::library_filename("neutts"));
        let api = unsafe { Api::load(Library::new(lib)?)? };
        ensure!(
            unsafe { CStr::from_ptr((api.version)()) }.to_bytes() == b"2.0.1",
            "expected NeuTTS 2.0.1"
        );
        let data = path(&runtime.join("neutts-data"))?;
        let mut options = unsafe { (api.options_default)() };
        options.n_threads = threads;
        options.data_dir = data.as_ptr();
        options.neural_engine = 2;
        options.telemetry = 0;
        let mut model = ptr::null_mut();
        let status = unsafe {
            (api.model_open)(
                path(&dir.join(BACKBONE))?.as_ptr(),
                path(&dir.join(DECODER))?.as_ptr(),
                &options,
                &mut model,
            )
        };
        ensure!(
            status == 0 && !model.is_null(),
            "model_open failed ({status})"
        );
        let mut this = Self {
            api,
            model,
            voices: BTreeMap::new(),
            _data: data,
        };
        let base = runtime.join("voices");
        let mut voices: Voices = serde_json::from_slice(&std::fs::read(base.join("voices.json"))?)?;
        voices.retain(|_, v| langs.contains(&v.language));
        for language in langs {
            ensure!(
                voices.values().any(|v| &v.language == language)
                    && unsafe {
                        (this.api.supports_language)(
                            model,
                            CString::new(language.as_str())?.as_ptr(),
                        ) != 0
                    },
                "language unavailable: {language}"
            );
        }
        for (id, v) in &voices {
            ensure!(
                id.bytes().all(|b| b.is_ascii_alphanumeric()),
                "invalid voice id"
            );
            let mut handle = ptr::null_mut();
            let status = unsafe {
                (this.api.voice_open)(
                    model,
                    path(&base.join(format!("{id}.mtv")))?.as_ptr(),
                    CString::new(v.transcript.as_str())?.as_ptr(),
                    CString::new(v.language.as_str())?.as_ptr(),
                    &mut handle,
                )
            };
            ensure!(
                status == 0 && !handle.is_null(),
                "voice_open {id} failed ({status})"
            );
            this.voices.insert(id.clone(), handle);
        }
        Ok((this, voices))
    }

    // None means reject/truncate: never send these samples to the client.
    pub fn speak(
        &mut self,
        voice: &str,
        language: &str,
        text: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<u8>>> {
        let mut audio = Buffer(&self.api, ptr::null_mut());
        let status = unsafe {
            (self.api.synthesize_stream)(
                self.model,
                self.voices[voice],
                CString::new(text)?.as_ptr(),
                CString::new(language)?.as_ptr(),
                0,
                progress,
                ptr::from_ref(&cancel).cast_mut().cast(),
                &mut audio.1,
            )
        };
        ensure!(!cancel(), "cancelled");
        if status == 1 {
            return Ok(None);
        } // INVALID_ARG includes overlong normalised text
        ensure!(
            status == 0 && !audio.1.is_null(),
            "synthesis failed ({status})"
        );
        if unsafe { (self.api.audio_cut_short)(audio.1) } != 0 {
            return Ok(None);
        }
        let mut n = 0;
        let pcm = unsafe { (self.api.audio_samples)(audio.1, &mut n) };
        ensure!(n > 0 && !pcm.is_null(), "empty audio");
        let samples = unsafe { std::slice::from_raw_parts(pcm, n) };
        let mut bytes = Vec::with_capacity(n * 2);
        for sample in samples {
            bytes.extend_from_slice(&((sample * 32768.).round() as i16).to_le_bytes());
        }
        Ok(Some(bytes))
    }
}
