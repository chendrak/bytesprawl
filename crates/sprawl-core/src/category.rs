//! File-type classification by extension, with folder-based hints for files
//! that have none.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Video,
    Audio,
    Image,
    Archive,
    Document,
    Code,
    App,
    Data,
    Model,
    Game,
    Other,
}

impl Category {
    pub const ALL: [Category; 11] = [
        Category::Video,
        Category::Audio,
        Category::Image,
        Category::Archive,
        Category::Document,
        Category::Code,
        Category::App,
        Category::Data,
        Category::Model,
        Category::Game,
        Category::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Video => "Video",
            Category::Audio => "Audio",
            Category::Image => "Images",
            Category::Archive => "Archives & disk images",
            Category::Document => "Documents",
            Category::Code => "Code & build output",
            Category::App => "Apps & libraries",
            Category::Data => "Databases & caches",
            Category::Model => "AI models & datasets",
            Category::Game => "Game data",
            Category::Other => "Other",
        }
    }

    /// The word that picks this type in a search: `type:<keyword>`.
    pub fn keyword(self) -> &'static str {
        match self {
            Category::Video => "video",
            Category::Audio => "audio",
            Category::Image => "images",
            Category::Archive => "archives",
            Category::Document => "documents",
            Category::Code => "code",
            Category::App => "apps",
            Category::Data => "data",
            Category::Model => "models",
            Category::Game => "games",
            Category::Other => "other",
        }
    }

    pub fn from_name(name: &str) -> Category {
        // ".zshrc" has no extension; "photo.JPG" does.
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return Category::Other;
        };
        if stem.is_empty() {
            return Category::Other;
        }
        match ext.to_ascii_lowercase().as_str() {
            "mp4" | "mov" | "mkv" | "avi" | "m4v" | "webm" | "wmv" | "flv" | "mts" | "m2ts"
            | "braw" | "r3d" | "prores" | "mpg" | "mpeg" | "3gp" => Category::Video,
            "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "aiff" | "aif" | "opus" | "caf"
            | "logicx" | "alac" | "mid" | "midi" | "band" | "exs" | "nki" | "ncw" => {
                Category::Audio
            }
            "jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "webp" | "tif" | "tiff" | "raw"
            | "cr2" | "cr3" | "nef" | "arw" | "dng" | "psd" | "bmp" | "svg" | "ico" | "icns"
            | "exr" | "hdr" | "tga" | "dds" | "ktx" | "ktx2" | "avif" | "afphoto" | "afdesign"
            | "kra" | "xcf" | "blend" | "fbx" | "obj" | "glb" | "gltf" | "usdz" => Category::Image,
            "zip" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" | "tar" | "dmg" | "iso" | "img"
            | "pkg" | "xip" | "zst" | "vmdk" | "vdi" | "qcow2" | "ipsw" | "lz4" | "lzma"
            | "cab" | "hdd" | "vhd" | "vhdx" | "raw.zst" | "sit" | "bundle" | "jar.gz" | "apfs"
            | "sparseimage" | "sparsebundle" | "dsk" | "ova" | "box" => Category::Archive,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "key" | "pages"
            | "numbers" | "txt" | "md" | "rtf" | "epub" | "odt" | "ods" | "odp" | "tex"
            | "mobi" | "azw3" | "eml" | "emlx" | "vcf" | "ics" => Category::Document,
            "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "js" | "mjs" | "cjs" | "ts" | "tsx"
            | "jsx" | "py" | "pyc" | "go" | "java" | "kt" | "swift" | "m" | "mm" | "rb" | "cs"
            | "json" | "toml" | "yaml" | "yml" | "html" | "css" | "scss" | "rlib" | "rmeta"
            | "o" | "a" | "class" | "d" | "pdb" | "dSYM" | "map" | "lock" | "sh" | "lua" | "gd"
            | "tscn" | "zig" | "el" | "elc" | "pch" | "pcm" | "swiftmodule" | "swiftdoc"
            | "xml" | "plist" | "ipynb" | "sql" | "wasm" | "ll" | "bc" | "incremental"
            | "fingerprint" | "timestamp" => Category::Code,
            "app" | "exe" | "dll" | "dylib" | "so" | "framework" | "jar" | "apk" | "aab"
            | "msi" | "deb" | "rpm" | "appx" | "msix" | "node" | "kext" | "appex" | "car"
            | "nib" | "storyboardc" | "metallib" | "tbd" => Category::App,
            "db" | "sqlite" | "sqlite3" | "db-wal" | "db-shm" | "wal" | "shm" | "cache" | "log"
            | "dat" | "pack" | "idx" | "data" | "asar" | "photoslibrary" | "vm" | "ldb"
            | "leveldb" | "realm" | "mdb" | "journal" | "tmp" | "temp" | "bak" | "old"
            | "localstorage" | "indexeddb" | "blob" | "dmp" | "core" => Category::Data,
            "safetensors" | "gguf" | "ggml" | "ckpt" | "pt" | "pth" | "onnx" | "mlmodel"
            | "mlpackage" | "mlx" | "npy" | "npz" | "h5" | "hdf5" | "parquet" | "arrow"
            | "feather" | "tfrecord" | "pb" | "tflite" | "bin" => Category::Model,
            "assets" | "ress" | "ress~" | "resource" | "pak" | "ucas" | "utoc" | "uasset"
            | "umap" | "unity3d" | "wad" | "vpk" | "bsa" | "ba2" | "esm" | "esp" | "gcf"
            | "sav" | "rpa" | "pck" | "forge" | "big" | "arc" | "acf" | "bank" | "fsb" | "wem"
            | "bnk" => Category::Game,
            _ => Category::Other,
        }
    }

    /// A type implied by a folder, inherited by extensionless files inside it.
    pub fn from_folder(name: &str) -> Option<Category> {
        let lower = name.to_ascii_lowercase();
        let ext = lower.rsplit_once('.').map(|(_, e)| e);
        match ext {
            Some(
                "app" | "framework" | "appex" | "kext" | "plugin" | "bundle" | "xpc" | "prefpane"
                | "saver",
            ) => {
                return Some(Category::App);
            }
            Some("photoslibrary" | "photolibrary") => return Some(Category::Image),
            Some("fcpbundle" | "imovielibrary" | "tvlibrary") => return Some(Category::Video),
            Some("musiclibrary" | "logicx") => return Some(Category::Audio),
            Some("git" | "xcodeproj" | "xcworkspace" | "dsym") => return Some(Category::Code),
            Some("mlpackage" | "mlmodelc") => return Some(Category::Model),
            _ => {}
        }
        match lower.as_str() {
            ".git" | "node_modules" | "target" | "site-packages" | "__pycache__" | ".venv"
            | "venv" | ".cargo" | ".rustup" | ".gradle" | ".m2" | "deriveddata" | ".npm"
            | ".pnpm-store" | "go" | ".swiftpm" => Some(Category::Code),
            "bin" | "sbin" | "libexec" | "macos" | "frameworks" | "lib" | "applications"
            | "cellar" => Some(Category::App),
            "caches" | "cache" | ".cache" | "logs" | "tmp" | "temp" | "indexeddb"
            | "service worker" | "gpucache" | "code cache" | "blob_storage" | "databases"
            | "local storage" | "session storage" => Some(Category::Data),
            "models" | ".lmstudio" | ".ollama" | "huggingface" | "checkpoints" | "datasets" => {
                Some(Category::Model)
            }
            "steamapps" | "steamlibrary" | "game assets" | "games" | "gog games" | "epic games" => {
                Some(Category::Game)
            }
            "movies" | "videos" => Some(Category::Video),
            "music" => Some(Category::Audio),
            "pictures" | "photos" => Some(Category::Image),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_case_insensitively() {
        assert_eq!(Category::from_name("Holiday.MOV"), Category::Video);
        assert_eq!(Category::from_name("Xcode_17.xip"), Category::Archive);
        assert_eq!(
            Category::from_name("model-00001.safetensors"),
            Category::Model
        );
        assert_eq!(
            Category::from_name("sharedassets1.assets.resS"),
            Category::Game
        );
        assert_eq!(Category::from_name("Makefile"), Category::Other);
        assert_eq!(Category::from_name(".zshrc"), Category::Other);
    }

    #[test]
    fn folder_hints() {
        assert_eq!(Category::from_folder("Slack.app"), Some(Category::App));
        assert_eq!(Category::from_folder(".git"), Some(Category::Code));
        assert_eq!(Category::from_folder("Caches"), Some(Category::Data));
        assert_eq!(Category::from_folder("Documents"), None);
    }
}
