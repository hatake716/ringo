use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const PEEK_PY: &str = r#"# Script used by LogicReinc.BlendFarm.Server for information extraction in Blender
# Assumes usage of structures from said assembly

#Start
import bpy
import sys
import json
import time
from multiprocessing import cpu_count

scn = bpy.context.scene

try:
    peekObj = dict(
        RenderWidth = scn.render.resolution_x,
        RenderHeight = scn.render.resolution_y,
        FrameStart = scn.frame_start,
        FrameEnd = scn.frame_end,
        Samples = scn.cycles.samples,
        Cameras = [],
        SelectedCamera = scn.camera.name,
        Scenes = [],
        SelectedScene = scn.name
    )
    for obj in scn.objects:
        if(obj.type == "CAMERA"):
            peekObj["Cameras"].append(obj.name);
            
    for scene in bpy.data.scenes:
        peekObj["Scenes"].append(scene.name);

    print("SUCCESS:" + json.dumps(peekObj) + "\n");

except Exception as e:
    print("EXCEPTION:" + str(e));
"#;

pub const EXTRACT_DEPENDENCIES_PY: &str = r#"# Script used by LogicReinc.BlendFarm.Server for information extraction in Blender
# Assumes usage of structures from said assembly

#Start
import bpy
import sys
import json
import time
from multiprocessing import cpu_count

scn = bpy.context.scene

try:

    print("Files:\n");
    for img in bpy.data.images:
        if(not img.packed_file and img.filepath):
            imgObj = dict(
                Type = "Image",
                Name = img.name,
                Path = bpy.path.abspath(img.filepath)
            );
            print("SUCCESS:" + json.dumps(imgObj) + "\n");




except Exception as e:
    print("EXCEPTION:" + str(e));
"#;

pub const RENDER_PY: &str = r#"# Script used by LogicReinc.BlendFarm.Server for rendering in Blender
# Assumes usage of structures from said assembly


#Workaround refers to:
# A sad requirement that works around a problem in Blender.
# Blender doesn't properly update before rendering in subsequent tasks in a batch
# It changes both rendering at the node as well as handling of incoming tiles
# It may cause artifacts and inaccuracies. And a newer (or perhaps even older) version of blender may have this fixed.
# Currently enabled by default because 2.91.0 has this issue.



#Start
import bpy
import sys
import json
import time
from multiprocessing import cpu_count

isPre3 = bpy.app.version < (3,0,0);
isPreEeveeRename = bpy.app.version < (4, 2, 0);

if(isPre3):
    print('Detected Blender >= 3.0.0\n');

argv = sys.argv
argv = argv[argv.index("--") + 1:]

scn = bpy.context.scene

jsonPathInitial = argv[0];
useContinue = len(argv) > 1 and argv[1] == 'True';

if(useContinue):
    print('Continuation enabled\n');
    

def useDevices(type, allowGPU, allowCPU):
    cyclesPref = bpy.context.preferences.addons["cycles"].preferences;
    
    #For older Blender Builds
    if (isPre3):
        cyclesPref.compute_device_type = type
        devs = cyclesPref.get_devices()
        cuda_devices, opencl_devices = cyclesPref.get_devices()
        print(cyclesPref.compute_device_type)
        
        devices = None;
        if(type == "CUDA"):
            devices = cuda_devices;
        elif(type == "OPTIX"):
            devices = cuda_devices;
        else:
            devices = opencl_devices;
        for d in devices:
            d.use = (allowCPU and d.type == "CPU") or (allowGPU and d.type != "CPU");
            print(type + " Device:", d["name"], d["use"]);
    #For Blender Builds >= 3.0
    else:
        cyclesPref.compute_device_type = type
        
        print(cyclesPref.compute_device_type)
        
        devices = None;
        if(type == "CUDA"):
            devices = cyclesPref.get_devices_for_type("CUDA");
        elif(type == "OPTIX"):
            devices = cyclesPref.get_devices_for_type("OPTIX");
        elif(type == "HIP"):
            devices = cyclesPref.get_devices_for_type("HIP");
        elif(type == "METAL"):
            devices = cyclesPref.get_devices_for_type("METAL");
        elif(type == "ONEAPI"):
            devices = cyclesPref.get_devices_for_type("ONEAPI");
        else:
            devices = cyclesPref.get_devices_for_type("OPENCL");
        print("Devices Found:", devices);
        if(len(devices) == 0):
            raise Exception("No devices found for type " + type + ", Unsupported hardware or platform?");
        for d in devices:
            d.use = (allowCPU and d.type == "CPU") or (allowGPU and d.type != "CPU");
            print(type + " Device:", d["name"], d["use"]);

#Renders provided settings with id to path
def renderWithSettings(renderSettings, id, path):
        #Dump
        print(json.dumps(renderSettings, indent = 4) + "\n");
        
        global scn;

        scen = renderSettings["Scene"];
        if(scen is None):
            scen = "";
        if(scen != ""):
            print("Rendering specified scene " + scen + "\n");
            scn = bpy.data.scenes[scen];
            if(scn is None):
                raise Exception("Unknown Scene :" + scen);


        # Parse Parameters
        frame = int(renderSettings["Frame"])

        # Set threading
        scn.render.threads_mode = 'FIXED';
        scn.render.threads = max(cpu_count(), int(renderSettings["Cores"]));
        
        if (isPre3):
            scn.render.tile_x = int(renderSettings["TileWidth"]);
            scn.render.tile_y = int(renderSettings["TileHeight"]);
        else:
            print("Blender > 3.0 doesn't support tile size, thus ignored");
        

        # Set constraints
        scn.render.use_border = True
        scn.render.use_crop_to_border = renderSettings["Crop"];
        if not renderSettings["Crop"]:
            scn.render.film_transparent = True;

        scn.render.border_min_x = float(renderSettings["X"])
        scn.render.border_max_x = float(renderSettings["X2"])
        scn.render.border_min_y = float(renderSettings["Y"])
        scn.render.border_max_y = float(renderSettings["Y2"])

        #Set Camera
        camera = renderSettings["Camera"];
        if(camera != None and camera != "" and bpy.data.objects[camera]):
            scn.camera = bpy.data.objects[camera];

        #Set Resolution
        scn.render.resolution_x = int(renderSettings["Width"]);
        scn.render.resolution_y = int(renderSettings["Height"]);
        scn.render.resolution_percentage = 100;

        #Set Samples
        scn.cycles.samples = int(renderSettings["Samples"]);

        scn.render.use_persistent_data = True;

        #Render Device
        renderType = int(renderSettings["ComputeUnit"]);
        engine = int(renderSettings["Engine"]);

        if(engine == 2): #Optix
            optixGPU = renderType == 1 or renderType == 3 or renderType == 11 or renderType == 12; #CUDA or CUDA_GPU_ONLY
            optixCPU = renderType != 3 and renderType != 12; #!CUDA_GPU_ONLY && !OPTIX_GPU_ONLY
            if(optixCPU and not optixGPU):
                scn.cycles.device = "CPU";
            else:
                scn.cycles.device = "GPU";
            useDevices("OPTIX", optixGPU, optixCPU);
        else: #Cycles/Eevee
            if renderType == 0: #CPU
                scn.cycles.device = "CPU";
                print("Use CPU");
            elif renderType == 1: #Cuda
                useDevices("CUDA", True, True);
                scn.cycles.device = "GPU";
                print("Use Cuda");
            elif renderType == 2: #OpenCL
                useDevices("OPENCL", True, True);
                scn.cycles.device = "GPU";
                print("Use OpenCL");
            elif renderType == 3: #Cuda (GPU Only)
                useDevices("CUDA", True, False);
                scn.cycles.device = 'GPU';
                print("Use Cuda (GPU)");
            elif renderType == 4: #OpenCL (GPU Only)
                useDevices("OPENCL", True, False);
                scn.cycles.device = 'GPU';
                print("Use OpenCL (GPU)");
            elif renderType == 5: #HIP
                useDevices("HIP", True, False);
                scn.cycles.device = 'GPU';
                print("Use HIP");
            elif renderType == 6: #HIP (GPU Only)
                useDevices("HIP", True, True);
                scn.cycles.device = 'GPU';
                print("Use HIP (GPU)");
            elif renderType == 7: #METAL
                useDevices("METAL", True, True);
                scn.cycles.device = 'GPU';
                print("Use METAL");
            elif renderType == 8: #METAL (GPU Only)
                useDevices("METAL", True, False);
                scn.cycles.device = 'GPU';
                print("Use METAL (GPU)");
            elif renderType == 9: #ONEAPI
                useDevices("ONEAPI", True, True);
                scn.cycles.device = 'GPU';
                print("Use ONEAPI");
            elif renderType == 10: #ONEAPI (GPU Only)
                useDevices("ONEAPI", True, False);
                scn.cycles.device = 'GPU';
                print("Use ONEAPI (GPU)");
            elif renderType == 11: #OptiX
                useDevices("OPTIX", True, True);
                scn.cycles.device = "GPU";
                print("Use OptiX");
            elif renderType == 12: #OptiX (GPU Only)
                useDevices("OPTIX", True, False);
                scn.cycles.device = "GPU";
                print("Use OptiX (GPU)");
        

        #Denoiser
        denoise = renderSettings["Denoiser"];
        if denoise is not None:
            if denoise == "None":
                scn.cycles.use_denoising = False;
            elif len(denoise) > 0:
                scn.cycles.use_denoising = True;
                scn.cycles.denoiser = denoise;

        fps = renderSettings["FPS"];
        if fps is not None and fps > 0:
            scn.render.fps = fps;

        if(engine == 1): #Eevee
            if(isPreEeveeRename):
                print("Using EEVEE");
                scn.render.engine = "BLENDER_EEVEE";
            else:
                print("Using EEVEE_NEXT");
                scn.render.engine = "BLENDER_EEVEE_NEXT";
        else:
            scn.render.engine = "CYCLES";

        # Set frame
        scn.frame_set(frame)
        
        # Set Output
        scn.render.filepath = path;


        # Render
        print("RENDER_START:" + str(id) + "\n", flush=True);

        bpy.ops.render.render(animation=False, write_still=True, use_viewport=False, layer="", scene = scen)

        print("SUCCESS:" + str(id) + "\n", flush=True);




def runBatch(jsonPath):
    print("Json Path:" + jsonPath + "\n");

    # Load Json
    print("Reading Json Config\n");
    jsonFile = open(jsonPath);
    jsonData = jsonFile.read();
    jsonFile.close();

    # Parse Json
    print("Parsing Json Config\n");
    renderSettingsBatch = json.loads(jsonData);

    isFirst = True
        
    scn.render.engine = "CYCLES"
    

    # Loop over batches
    for i in range(len(renderSettingsBatch)):
        current = renderSettingsBatch[i];
        renderSettings = current;
        
        renderFormat = renderSettings["RenderFormat"];
        if (not renderFormat):
            scn.render.image_settings.file_format = "PNG";
        else:
            scn.render.image_settings.file_format = renderFormat;

        output = renderSettings["Output"];
        id = renderSettings["TaskID"];

        #Workaround for scene not updating...
        if not isFirst and renderSettings["Workaround"] and (len(renderSettingsBatch) > 1 and i < len(renderSettingsBatch)):
            previous = renderSettingsBatch[i - 1];
            output = previous["Output"];
            id = previous["TaskID"];
            
        renderWithSettings(renderSettings, id, output);
        
        #Workaround for scene not updating...
        if (renderSettings["Workaround"] and len(renderSettingsBatch) > 1 and i == len(renderSettingsBatch) - 1):
            renderWithSettings(current, current["TaskID"], current["Output"]);

        isFirst = False

    print("BATCH_COMPLETE\n");

#Main

try:
    newJsonPath = jsonPathInitial;
    count = 0;
    while newJsonPath.strip():
        if(count > 0):
            print("Continue count: " + str(count));

        runBatch(newJsonPath);
        newJsonPath = "";
        
        if(useContinue):
            print("AWAITING CONTINUE:\n");
            newInput = input("");
            newInput = newInput.strip();
            print("Received:" + newInput + "\n");
            if(newInput):
                newJsonPath = newInput;
                count = count + 1;
            else:
                break;
        
except Exception as e:
    print("EXCEPTION:" + str(e));
"#;

pub const OS_NAME: &str = "linux64";

fn default_port() -> i32 {
    15000
}
fn default_broadcast_port() -> i32 {
    16342
}
fn default_blender_data() -> String {
    "BlenderData".to_string()
}
fn default_render_data() -> String {
    "RenderData".to_string()
}
fn default_blender_files() -> String {
    "BlenderFiles".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServerSettings {
    #[serde(default = "default_port")]
    pub port: i32,
    #[serde(default = "default_broadcast_port")]
    pub broadcast_port: i32,
    #[serde(default = "default_blender_data")]
    pub blender_data: String,
    #[serde(default = "default_render_data")]
    pub render_data: String,
    #[serde(default = "default_blender_files")]
    pub blender_files: String,
    #[serde(default)]
    pub bypass_script_update: bool,
    #[serde(default)]
    pub basic_security_password: Option<String>,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            port: default_port(),
            broadcast_port: default_broadcast_port(),
            blender_data: default_blender_data(),
            render_data: default_render_data(),
            blender_files: default_blender_files(),
            bypass_script_update: false,
            basic_security_password: None,
        }
    }
}

impl ServerSettings {
    pub fn load_from_dir(dir: &Path) -> Self {
        let path = dir.join("ServerSettings");
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<ServerSettings>(&raw) {
                return parsed;
            }
        }
        Self::default()
    }
}

pub fn resolve_relative(base_dir: &Path, sub: &str) -> PathBuf {
    let p = Path::new(sub);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

pub fn cpu_count() -> i32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(1)
}

pub fn machine_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "nixos".to_string()
}

pub fn custom_versions(base_dir: &Path) -> Vec<String> {
    let path = base_dir.join("VersionCustom");
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect()
}
