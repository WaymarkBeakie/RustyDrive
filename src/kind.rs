//! File categories, used to colour the treemap.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum Kind {
    Folder,
    Video,
    Image,
    Audio,
    Archive,
    Program,
    Document,
    Code,
    DiskImage,
    GameData,
    System,
    Other,
}

impl Kind {
    pub const ALL: [Kind; 12] = [
        Kind::Folder,
        Kind::Video,
        Kind::Image,
        Kind::Audio,
        Kind::Archive,
        Kind::Program,
        Kind::Document,
        Kind::Code,
        Kind::DiskImage,
        Kind::GameData,
        Kind::System,
        Kind::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Folder => "Folder",
            Kind::Video => "Video",
            Kind::Image => "Image",
            Kind::Audio => "Audio",
            Kind::Archive => "Archive",
            Kind::Program => "Program / library",
            Kind::Document => "Document",
            Kind::Code => "Code / build output",
            Kind::DiskImage => "Disk image / VM",
            Kind::GameData => "Game / app / AI model data",
            Kind::System => "System file",
            Kind::Other => "Other",
        }
    }

    /// Base RGB colour for treemap tiles.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Kind::Folder => [70, 72, 80],
            Kind::Video => [214, 76, 76],
            Kind::Image => [232, 160, 60],
            Kind::Audio => [200, 90, 190],
            Kind::Archive => [150, 110, 220],
            Kind::Program => [70, 140, 230],
            Kind::Document => [90, 190, 120],
            Kind::Code => [60, 190, 190],
            Kind::DiskImage => [230, 210, 80],
            Kind::GameData => [120, 170, 70],
            Kind::System => [150, 150, 160],
            Kind::Other => [115, 125, 140],
        }
    }

    pub fn classify(name: &str, is_dir: bool) -> Kind {
        if is_dir {
            return Kind::Folder;
        }
        if name.starts_with('$') {
            return Kind::System;
        }
        let ext = match name.rfind('.') {
            Some(i) if i + 1 < name.len() => &name[i + 1..],
            _ => return Kind::Other,
        };
        if ext.len() > 8 {
            return Kind::Other;
        }
        let ext = ext.to_ascii_lowercase();
        match ext.as_str() {
            "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg"
            | "m2ts" | "vob" => Kind::Video,
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "raw"
            | "cr2" | "nef" | "arw" | "dng" | "psd" | "svg" | "ico" | "tga" | "dds" | "exr"
            | "hdr" => Kind::Image,
            "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" => {
                Kind::Audio
            }
            "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "cab" | "tgz"
            | "lz4" => Kind::Archive,
            "exe" | "dll" | "sys" | "msi" | "msp" | "msix" | "appx" | "drv" | "ocx" | "so"
            | "lib" | "pdb" | "node" | "efi" | "mui" => Kind::Program,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "rtf"
            | "epub" | "one" | "pst" | "ost" => Kind::Document,
            "rs" | "c" | "cpp" | "h" | "hpp" | "cs" | "py" | "js" | "ts" | "tsx" | "jsx"
            | "java" | "go" | "json" | "xml" | "yaml" | "yml" | "toml" | "txt" | "md"
            | "log" | "html" | "css" | "ini" | "cfg" | "sql" | "rlib" | "rmeta" | "o"
            | "obj" | "d" | "ps1" | "bat" | "sh" | "pch" | "ipch" | "idb" | "ilk" | "iobj"
            | "ipdb" | "tlog" | "lastbuildstate" | "csv" => Kind::Code,
            "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd"
            | "avhdx" => Kind::DiskImage,
            "pak" | "ucas" | "utoc" | "bin" | "dat" | "cache" | "db" | "sqlite" | "bundle"
            | "assets" | "resource" | "vpk" | "bsa" | "ba2" | "forge" | "arc" | "blob"
            | "ldb" | "uasset" | "umap" | "blend" | "safetensors" | "ckpt" | "pt" | "pth"
            | "onnx" | "gguf" | "ggml" | "h5" | "npy" | "npz" | "parquet" | "data" | "cok" => {
                Kind::GameData
            }
            "etl" | "evtx" | "cat" | "manifest" | "regtrans-ms" | "blf" | "dmp" | "tmp"
            | "edb" | "jrs" | "chk" => Kind::System,
            _ => Kind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify() {
        assert_eq!(Kind::classify("movie.MKV", false), Kind::Video);
        assert_eq!(Kind::classify("pagefile.sys", false), Kind::Program);
        assert_eq!(Kind::classify("$MFT", false), Kind::System);
        assert_eq!(Kind::classify("README", false), Kind::Other);
        assert_eq!(Kind::classify("stuff.zip", true), Kind::Folder);
    }
}
