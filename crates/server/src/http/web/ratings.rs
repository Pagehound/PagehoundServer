use super::*;

pub(super) fn get(c: &Connection, u: &User, b: &Book) -> Api<Option<i64>> {
    let mate = companion(c, u, b)?;
    Ok(c.query_row("SELECT stars FROM ratings WHERE user=? AND item IN (?,?) ORDER BY updated DESC,item LIMIT 1",
        params![u.id,b.id,mate],|r|r.get(0)).optional()?)
}

pub(super) fn save(c: &Connection, u: &User, b: &Book, stars: Option<i64>) -> Api<()> {
    if stars.is_some_and(|s| !(1..=5).contains(&s)) {
        return Err(BAD);
    }
    let mate = companion(c, u, b)?;
    let at = now();
    for item in std::iter::once(&b.id).chain(mate.iter()) {
        if let Some(n) = stars {
            c.execute("INSERT INTO ratings(user,item,stars,updated) VALUES(?,?,?,?)
                ON CONFLICT(user,item) DO UPDATE SET stars=excluded.stars, updated=excluded.updated",params![u.id,item,n,at])?;
        } else {
            c.execute(
                "DELETE FROM ratings WHERE user=? AND item=?",
                params![u.id, item],
            )?;
        }
    }
    Ok(())
}

pub(super) fn form(b: &Book, key: &str, stars: Option<i64>) -> Markup {
    let fields = || html! {(field("csrf",key))(field("item",&b.id))};
    html! {
        div.rating data-item=(b.id){
            form.stars method="post" action="/web/change" aria-label="Your rating"{
                (fields())(field("op","rate"))
                @for n in 1..=5{
                    @let label=format!("Rate {} {}",n,if n==1{"star"}else{"stars"});
                    button.filled[n<=stars.unwrap_or_default()] name="stars" value=(n) aria-label=(label) title=(label) aria-pressed=(stars==Some(n)){
                        svg width="23" height="23" viewBox="0 0 24 24" aria-hidden="true" stroke="currentColor" stroke-width="1.55" stroke-linejoin="round"{
                            path d="M12 2.2 15 8.6 22 9.5 16.9 14.5 18.2 21.5 12 18.1 5.8 21.5 7.1 14.5 2 9.5 9 8.6Z"{}
                        }
                    }
                }
            }
            form.clear-rating method="post" action="/web/change" hidden[stars.is_none()]{
                (fields())button name="op" value="unrate" aria-label="Clear rating"{"Clear"}
            }
            small role="status"{}
        }
    }
}

pub(super) fn prompt(b: &Book, key: &str) -> Markup {
    html! {
        dialog.sheet #finished data-book=(b.id) aria-labelledby="finished-title"{
            button.dismiss data-dismiss aria-label="Close"{"×"}
            (view::cover(b,false))
            h2 #finished-title{"How was "(b.title)"?"}
            p.muted{"Only you can see your rating."}
            (form(b,key,None))
            button.later data-dismiss{"Maybe later"}
        }
    }
}
