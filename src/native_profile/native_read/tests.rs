//! Controlled process/transport tests, NOT native runtime interoperability.
use super::*;
use crate::native_delivery::wire::{ExactRef, Workspace};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

// Deliberately small fake executable. The real ownership/transcript checks are
// tested in Djinn; its error modes here test propagation, not native conformance.
const FAKE: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>
extern char **environ;
int main(int n, char **a) {
  if (n < 12 || strcmp(a[1], "worker") || strcmp(a[3], "--store") || strcmp(a[5], "--request")) return 3;
  const char *flags[] = {"--expected-authority-id=", "--expected-workspace-id=", "--expected-epoch=", "--expected-store-device=", "--expected-store-inode="};
  const char *values[5];
  for (int i=0;i<5;i++) { size_t len=strlen(flags[i]); if (strncmp(a[7+i],flags[i],len)) return 3; values[i]=a[7+i]+len; }
  int result = !strcmp(a[2],"result-read");
  if ((result && (n!=13 || strcmp(a[12],"--trust-local-controller"))) || (!result && n!=12)) return 3;
  for (char **e=environ;*e;e++) if (strcmp(*e,"LANG=C") && strcmp(*e,"LC_ALL=C") && strncmp(*e,"TMPDIR=",7)) return 3;
  char cwd[4096]; if(!getcwd(cwd,sizeof(cwd)) || !getenv("TMPDIR") || strcmp(getenv("TMPDIR"),cwd)) return 3;
  FILE *pid=fopen("child.pid","w"); if (!pid) return 3; fprintf(pid,"%d",getpid()); fclose(pid);
  int root=open(a[4],O_RDONLY|O_DIRECTORY|O_NOFOLLOW); struct stat m;
  if (root<0 || fstat(root,&m)) return 2;
  char dev[32],ino[32]; snprintf(dev,sizeof(dev),"%llu",(unsigned long long)m.st_dev); snprintf(ino,sizeof(ino),"%llu",(unsigned long long)m.st_ino);
  int b=openat(root,"binding",O_RDONLY|O_NOFOLLOW); FILE *binding=b<0?NULL:fdopen(b,"r");
  char authority[129],workspace[129],epoch[129];
  if (!binding || fscanf(binding,"%128s %128s %128s",authority,workspace,epoch)!=3) return 2;
  fclose(binding);
  if (strcmp(dev,values[3]) || strcmp(ino,values[4]) || strcmp(authority,values[0]) || strcmp(workspace,values[1]) || strcmp(epoch,values[2])) return 2;
  int modefd=openat(root,"mode",O_RDONLY|O_NOFOLLOW); FILE *modefile=modefd<0?NULL:fdopen(modefd,"r");
  char mode[64]="ok"; if(modefile){fscanf(modefile,"%63s",mode);fclose(modefile);}
  if (!strcmp(mode,"timeout")) { for(;;) pause(); }
  if (!strcmp(mode,"overflow")) { for(int i=0;i<300000;i++) putchar('x'); return 0; }
  if (!strcmp(mode,"malformed")) { puts("not json"); return 0; }
  if (!strcmp(mode,"owner") || !strcmp(mode,"transcript")) { puts("{\"contract\":\"djinn.worker-result-read.v1\",\"outcome\":\"unknown\",\"reason\":\"artifact_corrupt\"}"); return 2; }
  int request=open(a[6],O_RDONLY|O_NOFOLLOW); if(request<0) return 2;
  char selected[262145]; ssize_t selected_n=read(request,selected,sizeof(selected)-1); if(selected_n<0) return 2; selected[selected_n]=0; close(request);
  char name[64]; snprintf(name,sizeof(name),"response.%s",a[2]);
  if(!strcmp(a[2],"lookup")) {
    const char *op=strstr(selected,"\"target_operation\":\"reserve\"")?"reserve":strstr(selected,"\"target_operation\":\"admit\"")?"admit":"cancel";
    snprintf(name,sizeof(name),"response.lookup-%s",op);
  }
  int r=openat(root,name,O_RDONLY|O_NOFOLLOW); if(r<0) return 2;
  char buf[4096]; ssize_t count; while((count=read(r,buf,sizeof(buf)))>0) if(fwrite(buf,1,count,stdout)!=(size_t)count) return 2;
  close(r); close(root);
  return !strcmp(mode,"exit")?2:0;
}
"#;

struct Authorization {
    calls: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<(ReadOperation, Value)>>>,
    deny_on: usize,
}
impl HistoricalReadAuthority for Authorization {
    fn authorize(&self, _: &StoreBinding, op: ReadOperation, selector: &Value) -> Result<()> {
        self.observed.lock().unwrap().push((op, selector.clone()));
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        require(n != self.deny_on, "test_historical_read_revoked")
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    adapter: NativeRead,
    root: File,
    binding: StoreBinding,
    calls: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<(ReadOperation, Value)>>>,
}
impl Fixture {
    fn new(deny_on: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("controlled.c");
        let binary = dir.path().join("controlled-reader");
        fs::write(&source, FAKE).unwrap();
        assert!(
            Command::new("/usr/bin/cc")
                .env_clear()
                .env("PATH", "/usr/bin")
                .env("TMPDIR", dir.path())
                .arg(&source)
                .arg("-o")
                .arg(&binary)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        let file = File::open(&binary).unwrap();
        let executable = SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: ExactRef {
                id: "controlled-source".into(),
                sha256: codec::bytes_hash(FAKE.as_bytes()),
            },
            build_ref: ExactRef {
                id: "controlled-build".into(),
                sha256: codec::bytes_hash(&fs::read(&binary).unwrap()),
            },
        };
        let store = dir.path().join("store");
        let scratch = dir.path().join("io");
        for p in [&store, &scratch] {
            fs::create_dir(p).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(store.join("binding"), b"authority workspace epoch").unwrap();
        let root = File::open(&store).unwrap();
        let binding = StoreBinding {
            store_ref: ExactRef {
                id: "controlled-store".into(),
                sha256: codec::bytes_hash(b"store"),
            },
            authority_id: "authority".into(),
            workspace_binding: Workspace {
                workspace_id: "workspace".into(),
                epoch_id: "epoch".into(),
            },
            root_identity: identity(&root).unwrap(),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let mut adapter = NativeRead::new(
            executable,
            store,
            scratch,
            Box::new(Authorization {
                calls: calls.clone(),
                observed: observed.clone(),
                deny_on,
            }),
        )
        .unwrap();
        // There is no production constructor for a controlled process reader.
        // This fake must never mint native-runtime provenance, even with real I/O.
        adapter.mode = Mode::Controlled;
        Self {
            dir,
            adapter,
            root,
            binding,
            calls,
            observed,
        }
    }
    fn mode(&self, mode: &str) {
        fs::write(self.adapter.store_path.join("mode"), mode).unwrap();
    }
    fn request(&self, op: ReadOperation) -> Value {
        let caller = json!({"authority_id":self.binding.authority_id,"run_id":"run","assignment_id":"assignment","attempt_id":"attempt"});
        let r = json!({"id":"reservation","sha256":"0".repeat(64)});
        match op {
            ReadOperation::Lookup => {
                json!({"contract":codec::CONTRACT,"caller":caller,"target_operation":"reserve","request_id":"original-key"})
            }
            ReadOperation::Inspect | ReadOperation::Result => {
                json!({"contract":codec::CONTRACT,"caller":caller,"reservation_ref":r})
            }
            ReadOperation::ResultRead => {
                json!({"contract":RESULT_READ,"caller":caller,"reservation_ref":r,"seal_ref":r,"artifact_ref":r,"offset":0,"max_bytes":16384})
            }
        }
    }
    fn respond(&self, op: ReadOperation) -> Value {
        let selector = self.request(op);
        let (verb, response) = match op {
            ReadOperation::Lookup => (
                "lookup-reserve",
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","receipt_ref":null,"receipt":null,"current":null}),
            ),
            ReadOperation::Inspect => (
                "inspect",
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","observation":null}),
            ),
            ReadOperation::Result => (
                "result",
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"available","observation":null,"seal_ref":null,"seal":null}),
            ),
            ReadOperation::ResultRead => (
                "result-read",
                json!({"contract":RESULT_READ,"selector":selector,"outcome":"available","total_bytes":2,"bytes":[0,255],"next_offset":2,"complete":true}),
            ),
        };
        // Transport fixtures are intentionally not trusted evidence. The public
        // verifier independently rejects these incomplete metadata DTOs.
        fs::write(
            self.adapter.store_path.join(format!("response.{verb}")),
            codec::canonical(&response).unwrap(),
        )
        .unwrap();
        selector
    }
    fn read(&self, op: ReadOperation) -> Result<Vec<u8>> {
        self.adapter.read(
            &self.root,
            &self.binding,
            op,
            &codec::canonical(&self.request(op))?,
        )
    }
    fn clean_and_reaped(&self) {
        let entries: Vec<_> = fs::read_dir(&self.adapter.scratch_path)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            entries.iter().all(|n| n == "child.pid"),
            "request file leaked"
        );
        if let Ok(pid) = fs::read_to_string(self.adapter.scratch_path.join("child.pid")) {
            let pid: i32 = pid.parse().unwrap();
            let mut status = 0;
            // Cleanup assertion only, never authorization or runtime evidence.
            assert_eq!(
                unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }
    }
}

#[test]
fn controlled_process_uses_pinned_descriptor_exact_flags_sanitized_environment() {
    let f = Fixture::new(usize::MAX);
    fs::rename(
        f.dir.path().join("controlled-reader"),
        f.dir.path().join("retained-reader"),
    )
    .unwrap();
    fs::write(
        f.dir.path().join("controlled-reader"),
        b"not executable code",
    )
    .unwrap();
    for op in [
        ReadOperation::Lookup,
        ReadOperation::Inspect,
        ReadOperation::Result,
        ReadOperation::ResultRead,
    ] {
        let request = f.respond(op);
        let raw = f.read(op).unwrap();
        assert_eq!(
            crate::native_delivery::parse_json(&raw).unwrap()["selector"],
            request
        );
        f.clean_and_reaped();
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 8);
    for (index, (op, request)) in f.observed.lock().unwrap().iter().enumerate() {
        assert_eq!(*request, f.request(*op));
        assert!(index < 8);
    }
    assert_eq!(f.adapter.provenance(), Mode::Controlled);
}

#[test]
fn controlled_process_preserves_hyphen_prefixed_selected_ids() {
    let mut f = Fixture::new(usize::MAX);
    for (authority, workspace, epoch) in [
        ("-authority", "-workspace", "-epoch"),
        ("--expected-workspace-id", "--expected-epoch", "--store"),
    ] {
        f.binding.authority_id = authority.into();
        f.binding.workspace_binding.workspace_id = workspace.into();
        f.binding.workspace_binding.epoch_id = epoch.into();
        fs::write(
            f.adapter.store_path.join("binding"),
            format!("{authority} {workspace} {epoch}"),
        )
        .unwrap();
        for op in [
            ReadOperation::Lookup,
            ReadOperation::Inspect,
            ReadOperation::Result,
            ReadOperation::ResultRead,
        ] {
            let request = f.respond(op);
            let raw = f.read(op).unwrap();
            assert_eq!(
                crate::native_delivery::parse_json(&raw).unwrap()["selector"],
                request
            );
            f.clean_and_reaped();
        }
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 16);
    assert_eq!(f.adapter.provenance(), Mode::Controlled);
}

#[test]
fn controlled_process_revocation_prevents_spawn_or_withholds_completed_output() {
    for deny_on in [1, 2] {
        let f = Fixture::new(deny_on);
        f.respond(ReadOperation::ResultRead);
        assert_eq!(
            f.read(ReadOperation::ResultRead).unwrap_err().code(),
            "test_historical_read_revoked"
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), deny_on);
        assert_eq!(
            f.adapter.scratch_path.join("child.pid").exists(),
            deny_on == 2
        );
        f.clean_and_reaped();
    }
}

#[test]
fn controlled_process_failures_bounds_and_stop_reap_release_no_body() {
    let mut f = Fixture::new(usize::MAX);
    f.respond(ReadOperation::ResultRead);
    f.adapter.budget = Duration::from_millis(150);
    for mode in [
        "timeout",
        "overflow",
        "malformed",
        "exit",
        "owner",
        "transcript",
    ] {
        f.mode(mode);
        assert!(f.read(ReadOperation::ResultRead).is_err(), "{mode}");
        f.clean_and_reaped();
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 12);
    fs::set_permissions(
        f.dir.path().join("controlled-reader"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        f.read(ReadOperation::ResultRead).unwrap_err().code(),
        "native_read_spawn_unavailable"
    );
    f.clean_and_reaped();
    assert_eq!(f.calls.load(Ordering::SeqCst), 14);
}

#[test]
fn controlled_process_checks_actual_selected_store_not_foreign_copied_bytes() {
    let f = Fixture::new(usize::MAX);
    f.respond(ReadOperation::ResultRead);
    fs::write(
        f.adapter.store_path.join("binding"),
        b"authority workspace foreign-epoch",
    )
    .unwrap();
    assert!(f.read(ReadOperation::ResultRead).is_err());
    f.clean_and_reaped();
    fs::rename(&f.adapter.store_path, f.dir.path().join("retained-store")).unwrap();
    assert!(f.read(ReadOperation::ResultRead).is_err());
    assert!(!f.adapter.store_path.exists());
    fs::create_dir(&f.adapter.store_path).unwrap();
    fs::set_permissions(&f.adapter.store_path, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(
        f.dir.path().join("retained-store/binding"),
        f.adapter.store_path.join("binding"),
    )
    .unwrap();
    fs::copy(
        f.dir.path().join("retained-store/response.result-read"),
        f.adapter.store_path.join("response.result-read"),
    )
    .unwrap();
    assert!(f.read(ReadOperation::ResultRead).is_err());
    f.clean_and_reaped();
}

#[test]
fn controlled_process_composes_with_private_profile_and_full_result_verifier() {
    use crate::native_profile::trust::{AttemptSelection, ProfileHost};
    struct ControlledHost;
    impl ProfileHost for ControlledHost {
        fn approve_components(
            &self,
            data: &ProfileData,
            _: &StoreBinding,
            _: &SelectedExecutable,
            _: &SelectedExecutable,
        ) -> Result<()> {
            require(data.mode == Mode::Controlled, "test_no_native_conformance")
        }
    }
    let mut f = Fixture::new(usize::MAX);
    let vectors: Value = serde_json::from_str(include_str!(
        "../../coordination/pilot-contract-v1-vectors.json"
    ))
    .unwrap();
    let c = &vectors["chain"];
    f.binding.authority_id = "fixture-authority".into();
    fs::write(
        f.adapter.store_path.join("binding"),
        b"fixture-authority workspace epoch",
    )
    .unwrap();
    for op in ["reserve", "admit", "cancel"] {
        let request = &c[format!("{op}_request")];
        let receipt = &c[format!("{op}_receipt")];
        let response = json!({"contract":codec::CONTRACT,"selector":{"contract":codec::CONTRACT,"caller":request["caller"],"target_operation":op,"request_id":request["request_id"]},
            "outcome":"found","receipt_ref":wire::receipt_ref(receipt).unwrap(),"receipt":receipt,"current":c["lookup_completed"]["current"]});
        fs::write(
            f.adapter.store_path.join(format!("response.lookup-{op}")),
            codec::canonical(&response).unwrap(),
        )
        .unwrap();
    }
    let read_selector = json!({"contract":codec::CONTRACT,"caller":c["reserve_request"]["caller"],"reservation_ref":c["reservation_ref"]});
    let result = json!({"contract":codec::CONTRACT,"selector":read_selector,"outcome":"available","observation":c["lookup_completed"]["current"],"seal_ref":c["seal_ref"],"seal":c["result_seal"]});
    fs::write(
        f.adapter.store_path.join("response.result"),
        codec::canonical(&result).unwrap(),
    )
    .unwrap();
    let chunk = json!({"contract":RESULT_READ,"selector":{"contract":RESULT_READ,"caller":read_selector["caller"],"reservation_ref":c["reservation_ref"],"seal_ref":c["seal_ref"],
        "artifact_ref":{"id":c["result_seal"]["result"]["id"],"sha256":c["result_seal"]["result"]["sha256"]},"offset":0,"max_bytes":16384},
        "outcome":"available","total_bytes":17,"bytes":b"Fixture finding.\n".as_slice(),"next_offset":17,"complete":true});
    fs::write(
        f.adapter.store_path.join("response.result-read"),
        codec::canonical(&chunk).unwrap(),
    )
    .unwrap();
    let reference = |name: &str| ExactRef {
        id: name.into(),
        sha256: codec::bytes_hash(name.as_bytes()),
    };
    let coven_path = f.dir.path().join("selected-coven");
    fs::write(&coven_path, b"inert controlled coven build").unwrap();
    let coven_file = File::open(coven_path).unwrap();
    let coven = SelectedExecutable {
        identity: identity(&coven_file).unwrap(),
        file: coven_file,
        source_ref: reference("coven-inventory"),
        build_ref: ExactRef {
            id: "coven-build".into(),
            sha256: codec::bytes_hash(b"inert controlled coven build"),
        },
    };
    let djinn = SelectedExecutable {
        file: f.adapter.executable.file.try_clone().unwrap(),
        identity: f.adapter.executable.identity.clone(),
        source_ref: f.adapter.executable.source_ref.clone(),
        build_ref: f.adapter.executable.build_ref.clone(),
    };
    let data = ProfileData {
        mode: Mode::Controlled,
        contract_refs: vec![reference("contract")],
        vector_refs: vec![reference("vectors")],
        coven_source_ref: coven.source_ref.clone(),
        coven_build_ref: coven.build_ref.clone(),
        djinn_source_ref: djinn.source_ref.clone(),
        djinn_build_ref: djinn.build_ref.clone(),
        adapter_ref: reference("controlled-selected-adapter"),
        store_binding_ref: ExactRef {
            id: "store-binding".into(),
            sha256: codec::bytes_hash(
                &codec::canonical(&serde_json::to_value(&f.binding).unwrap()).unwrap(),
            ),
        },
        conformance_ref: reference("controlled-conformance"),
    };
    let attempt = AttemptSelection {
        reserve: c["reserve_request"].clone(),
        admit: Some(c["admit_request"].clone()),
        cancellations: vec![c["cancel_request"].clone()],
        source_manifest_ref: Some(reference("selected-source-manifest")),
    };
    let profile = NativeProfile::provision(
        data,
        f.binding.clone(),
        f.root.try_clone().unwrap(),
        [coven, djinn],
        Box::new(f.adapter),
        attempt,
        Box::new(ControlledHost),
    )
    .unwrap();
    let proof = ProofSelector::decode(
        &codec::canonical(&json!({"kind":"result","selector":read_selector})).unwrap(),
    )
    .unwrap();
    let evidence = NativeVerifier.verify(&profile, proof, 2000).unwrap();
    assert_eq!(evidence.record()["origin"], "controlled_producer");
    assert_eq!(evidence.result_bytes().unwrap(), b"Fixture finding.\n");
    assert_eq!(f.calls.load(Ordering::SeqCst), 10);
    assert_eq!(fs::read_dir(f.dir.path().join("io")).unwrap().count(), 1);
}
