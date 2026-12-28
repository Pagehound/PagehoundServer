//! Minimal wire fixtures for direct-play trials, not a catalog.
use super::*;

const LIB: &str = "20000000-0000-4000-8000-000000000001";
pub const USER: &str = "20000000-0000-4000-8000-000000000002";
const BOOK: &str = "20000000-0000-4000-8000-000000000003";
const VERSION: &str = "2.39.0";

pub async fn status() -> Json<Value> {
    Json(
        json!({"app":"audiobookshelf","serverVersion":VERSION,"isInit":true,"language":"en-us",
        "authMethods":["local"],"authFormData":{"authLoginCustomMessage":""}}),
    )
}

fn shelf() -> Value {
    json!({"id":LIB,"name":"Pagehound trial","displayOrder":1,"icon":"audiobooks","mediaType":"book","folders":[],"settings":{}})
}

impl Trial {
    fn place(&self, p: &Playback) -> Option<Value> {
        p.updated.map(|updated| {
            json!({"id":"trial-progress","userId":USER,"libraryItemId":self.item,
            "episodeId":null,"mediaItemType":"book","mediaItemId":BOOK,"duration":self.duration,
            "currentTime":p.current,"progress":p.current/self.duration,"isFinished":false,
            "hideFromContinueListening":false,"ebookLocation":null,"ebookProgress":0,
            "lastUpdate":updated,"startedAt":self.started,"finishedAt":null})
        })
    }

    pub fn account(&self, p: &Playback) -> Value {
        let progress: Vec<_> = self.place(p).into_iter().collect();
        json!({"user":{"id":USER,"type":"user","username":"dev","isActive":true,"isLocked":false,
            "token":null,"mediaProgress":progress,"bookmarks":[],
            "seriesHideFromContinueListening":[],"librariesAccessible":[],"itemTagsSelected":[],
            "permissions":{"download":true,"accessAllLibraries":true,"accessAllTags":true,
            "accessExplicitContent":true,"update":false,"delete":false,"upload":false}},
            "userDefaultLibraryId":LIB,"serverSettings":{"version":VERSION,"language":"en-us",
            "bookshelfView":1,"homeBookshelfView":1,"chromecastEnabled":false},"ereaderDevices":[]})
    }

    fn book(&self) -> Value {
        let size = self.audio.len();
        let meta = json!({"filename":"Meadow.m4b","ext":".m4b","path":"/Meadow/Meadow.m4b",
            "relPath":"Meadow.m4b","size":size,"mtimeMs":self.started,"ctimeMs":self.started,"birthtimeMs":self.started});
        let track = json!({"index":1,"ino":"1","metadata":meta,"duration":self.duration,
            "title":"Meadow.m4b","startOffset":0,"mimeType":"audio/mp4","codec":"aac",
            "contentUrl":format!("/api/items/{}/file/1",self.item),"chapters":[],"metaTags":{},
            "addedAt":self.started,"updatedAt":self.started,"exclude":false,"manuallyVerified":false});
        json!({"id":self.item,"libraryId":LIB,"folderId":"trial","path":"/Meadow","relPath":"Meadow",
            "ino":"2","isFile":false,"isMissing":false,"isInvalid":false,"mediaType":"book",
            "numFiles":1,"size":size,"addedAt":self.started,"updatedAt":self.started,
            "libraryFiles":[{"ino":"1","metadata":meta,"fileType":"audio","addedAt":self.started,"updatedAt":self.started}],
            "media":{"id":BOOK,"libraryItemId":self.item,"size":size,"coverPath":null,"tags":[],
            "metadata":{"title":"Meadow","titleIgnorePrefix":"Meadow","authorName":"Ann Author",
            "authors":[{"id":"author","name":"Ann Author"}],"narrators":[],"narratorName":"",
            "series":[],"seriesName":"","genres":[],"description":"Synthetic playback trial",
            "explicit":false,"abridged":false},"duration":self.duration,"numTracks":1,
            "numAudioFiles":1,"tracks":[track],"audioFiles":[track],"chapters":[],"numChapters":0,"ebookFile":null}})
    }

    pub fn start(&self, id: Uuid, current: f64, body: &Value) -> Value {
        let book = self.book();
        let time = now();
        json!({"id":id,"userId":USER,"libraryId":LIB,"libraryItemId":self.item,"bookId":BOOK,
            "episodeId":null,"mediaType":"book","mediaMetadata":book["media"]["metadata"],
            "chapters":[],"displayTitle":"Meadow","displayAuthor":"Ann Author","coverPath":null,
            "duration":self.duration,"playMethod":0,"mediaPlayer":body["mediaPlayer"].as_str().unwrap_or("unknown"),
            "serverVersion":VERSION,"timeListening":0,"startTime":current,"currentTime":current,
            "startedAt":time,"updatedAt":time,"audioTracks":book["media"]["tracks"],
            "libraryItem":book,"deviceInfo":body["deviceInfo"]})
    }
}

pub async fn libraries(State(t): State<Lab>, h: HeaderMap) -> Reply {
    drop(t.authorize(&h)?);
    Ok(Json(json!({"libraries":[shelf()]})))
}

fn check_library(t: &Trial, h: &HeaderMap, id: &str) -> Result<(), Code> {
    drop(t.authorize(h)?);
    if id != LIB {
        return Err(Code::NOT_FOUND);
    }
    Ok(())
}

pub async fn library(State(t): State<Lab>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    check_library(&t, &h, &id)?;
    Ok(Json(shelf()))
}

pub async fn shelves(State(t): State<Lab>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    check_library(&t, &h, &id)?;
    Ok(Json(
        json!([{"id":"recently-added","label":"Recently Added",
        "labelStringKey":"LabelRecentlyAdded","type":"book","total":1,"entities":[t.book()]}]),
    ))
}

pub async fn items(State(t): State<Lab>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    check_library(&t, &h, &id)?;
    Ok(Json(
        json!({"results":[t.book()],"total":1,"limit":0,"page":0,"offset":0,
        "mediaType":"book","sortDesc":false,"minified":false,"collapseseries":false,"include":""}),
    ))
}

pub async fn item(State(t): State<Lab>, h: HeaderMap, Path(id): Path<Uuid>) -> Reply {
    drop(t.authorize(&h)?);
    t.check(id)?;
    Ok(Json(t.book()))
}

pub async fn progress(State(t): State<Lab>, h: HeaderMap, Path(id): Path<Uuid>) -> Reply {
    let p = t.authorize(&h)?;
    t.check(id)?;
    t.place(&p).map(Json).ok_or(Code::NOT_FOUND)
}
