use crate::{Agreed, Layer};
use std::io;
use std::path::{Path, PathBuf};
use std::{fs, io::ErrorKind};

/// Apple's files that were taken for the layers the user chose, a folder for each layer. Apps and
/// their data are never in here, so a layer goes without them.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The folder is made when the first file comes, not before.
    pub fn at(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    pub fn folder(&self, layer: Layer) -> PathBuf {
        self.root.join(layer.key())
    }

    /// Takes one file of the system the user brought, to the same place below the layer's folder.
    pub fn take(&self, _: Agreed, layer: Layer, from: &Path, place: &Path) -> io::Result<()> {
        let inside = place
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !inside || place.as_os_str().is_empty() {
            let why = format!("{} leads out of the layer's folder", place.display());
            return Err(io::Error::new(ErrorKind::InvalidInput, why));
        }
        let to = self.folder(layer).join(place);
        fs::create_dir_all(to.parent().expect("a file in a folder"))?;
        fs::copy(from.join(place), to).map(drop)
    }

    /// Removes everything that was taken for `layer`, and the store itself once it is empty.
    pub fn forget(&self, layer: Layer) -> io::Result<()> {
        match fs::remove_dir_all(self.folder(layer)) {
            Err(why) if why.kind() == ErrorKind::NotFound => return Ok(()),
            done => done?,
        }
        match fs::read_dir(&self.root)?.next() {
            None => fs::remove_dir(&self.root),
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NOTICE;

    #[test]
    fn g_fr9_every_file_that_was_taken_goes_with_its_layer() {
        let here = std::env::temp_dir().join(format!("dsg-layers-{}-store", std::process::id()));
        let (theirs, place) = (here.join("theirs"), Path::new("System/Library/one"));
        fs::create_dir_all(theirs.join("System/Library")).unwrap();
        fs::write(theirs.join(place), "one").unwrap();
        fs::write(here.join("an-app-s-data"), "kept").unwrap();
        let store = Store::at(here.join("layers"));
        assert!(!here.join("layers").exists());

        let agreed = Agreed::from_answer(NOTICE, true).unwrap();
        store.take(agreed, Layer::Base, &theirs, place).unwrap();
        store.take(agreed, Layer::Web, &theirs, place).unwrap();
        assert!(store
            .take(agreed, Layer::Web, &theirs, Path::new("../out"))
            .is_err());
        store.forget(Layer::Base).unwrap();
        assert_eq!(
            fs::read(store.folder(Layer::Web).join(place)).unwrap(),
            b"one"
        );
        store.forget(Layer::Web).unwrap();
        store.forget(Layer::Web).unwrap();
        assert!(!here.join("layers").exists());
        assert!(here.join("an-app-s-data").exists() && theirs.join(place).exists());
        fs::remove_dir_all(here).unwrap();
    }
}
