use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Directory {
    Collections,
    Series,
    Genres,
}

struct Stack {
    id: String,
    name: String,
    personal: bool,
    count: i64,
    art: Vec<Markup>,
}

// Keep empty collections, but only count and illustrate books visible to this reader.
// Use the same group ID and edition grouping as the destination library filter.
fn stacks(c: &Connection, u: &User, directory: Directory) -> Api<Vec<Stack>> {
    let source = match directory {
        Directory::Genres => {
            "SELECT label,label,0,work,0 FROM (
                SELECT work,min(name) OVER (PARTITION BY name COLLATE NOCASE) AS label
                FROM book_genres WHERE user=?1
            )"
        }
        Directory::Series => {
            "SELECT x.value->>'id', x.value->>'name', 0, i.id, CAST(x.value->>'sequence' AS REAL)
             FROM visible i, json_each(i.data,'$.series') x"
        }
        Directory::Collections => {
            "SELECT s.id,s.name,0,i.id,m.rank FROM shelves s
             JOIN library_access g ON g.library=s.library AND g.user=?1
             LEFT JOIN shelf_books m ON m.shelf=s.id
             LEFT JOIN visible i ON i.id=m.item AND i.library=s.library
             UNION ALL
             SELECT x.id,x.name,1,i.id,m.added FROM collections x
             LEFT JOIN membership m ON m.collection=x.id
             LEFT JOIN visible i ON i.id=m.item WHERE x.user=?1"
        }
    };
    let mut query=c.prepare(&format!("WITH visible AS MATERIALIZED (
        SELECT i.id,i.title,i.author,i.kind,i.library,i.data,rw.work AS work
        FROM editions i JOIN library_access g ON g.library=i.library AND g.user=?1
        JOIN reader_works rw ON rw.user=?1 AND rw.item=i.id
        WHERE i.active=1
    ), members(gid,name,personal,item,seq) AS ({source}), distinct_books AS (
        SELECT m.*,i.title,i.author,i.kind,
            row_number() OVER (PARTITION BY gid,i.work ORDER BY i.kind='epub' DESC,seq,item,name) AS edition
        FROM members m LEFT JOIN visible i ON i.id=m.item
    ), ranked AS (
        SELECT *,count(item) OVER (PARTITION BY gid) AS n,
            row_number() OVER (PARTITION BY gid ORDER BY item IS NULL,seq,title,item) AS pos
        FROM distinct_books WHERE edition=1
    ) SELECT gid,name,personal,n,item,title,author,kind FROM ranked WHERE pos<=3 ORDER BY gid,pos"))?;
    let mut rows = query.query([&u.id])?;
    let mut groups: Vec<Stack> = Vec::new();
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        if groups.last().is_none_or(|g| g.id != id) {
            groups.push(Stack {
                id,
                name: r.get(1)?,
                personal: r.get(2)?,
                count: r.get(3)?,
                art: vec![],
            });
        }
        if let Some(item) = r.get::<_, Option<String>>(4)? {
            groups.last_mut().unwrap().art.push(view::jacket_art(
                &item,
                &r.get::<_, String>(5)?,
                &r.get::<_, String>(6)?,
                r.get::<_, String>(7)? == "audio",
                false,
            ));
        }
    }
    groups.sort_by_cached_key(|g| g.name.to_lowercase());
    Ok(groups)
}

pub(super) fn index(
    c: &Connection,
    u: &User,
    key: &str,
    directory: Directory,
    scope: &str,
) -> Api<Markup> {
    let groups = stacks(c, u, directory)?;
    let (filter, empty) = match directory {
        Directory::Series => ("series", "Books with series information will appear here."),
        Directory::Genres => ("genre", "No books in your library have genres yet."),
        Directory::Collections => (
            "collection",
            "Create a collection, then add books from their book pages.",
        ),
    };
    Ok(html! {
        @if directory==Directory::Collections{
            div.shelftop{
                h1.grow{"Collections"}
                (view::scope_filter("/collections",&Options{scope:scope.into(),..Default::default()},libraries::activated(c)? && libraries::capable(c,u)?))
                details{
                    summary.primary{"＋ New collection"}
                    form.row method="post" action="/web/change"{
                        (field("csrf",key))(field("op","create"))
                        label.grow{"Collection name" input name="label" required maxlength="100";}
                        button.primary{"Create collection"}
                    }
                }
            }
        }
        @if groups.is_empty(){
            p.muted{(empty)}
        }
        div.stacks{
            @for g in groups{
                article.group{
                    a href=(view::scoped(&format!("/library?{filter}={}",enc(&g.id)),scope)){
                        div.pile data-size=(g.art.len()) aria-hidden="true"{
                            @if g.art.is_empty(){
                                svg width="64" height="64" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1" fill="none" stroke-linejoin="round"{
                                    path d="M12 7Q8 4 2 6V19Q8 17 12 20Q16 17 22 19V6Q16 4 12 7V20"{}
                                }
                            }
                            @for art in g.art{(art)}
                        }
                        h3{(g.name)}
                        small{(g.count)(if g.count==1{" book"}else{" books"})@if directory==Directory::Collections&&!g.personal{" · Shared"}}
                    }
                    @if g.personal{
                        details{
                            summary aria-label=(format!("Edit {}",g.name)){"Edit"}
                            form method="post" action="/web/change"{
                                (field("csrf",key))(field("key",&g.id))
                                label{"Name" input name="label" value=(g.name) maxlength="100" required;}
                                button name="op" value="rename"{"Rename"}
                                details{summary{"Delete collection"}p{"All books and saved places will stay in your library."}button name="op" value="delete"{"Confirm deletion"}}
                            }
                        }
                    }
                }
            }
        }
    })
}
