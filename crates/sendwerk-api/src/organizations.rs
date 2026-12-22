//! Organization management uses authenticated sessions. The instance access
//! code, guest vouchers and recipient links never authorize administration.
use super::*;
use sendwerk_core::{Organization, Retention, Role, Team, TransferOrganization};
use sendwerk_db::OrganizationError;
use std::collections::BTreeMap;

fn org_error(error: OrganizationError) -> ApiError {
    match error {
        OrganizationError::NotFound => ApiError::TransferNotFound,
        OrganizationError::Forbidden => ApiError::Forbidden,
        OrganizationError::Invalid(message) => ApiError::BadRequest(message),
        OrganizationError::Db(error) => ApiError::Db(error),
    }
}

fn account(user: auth::CurrentUser) -> Result<User, ApiError> {
    user.0.ok_or(ApiError::Unauthorized)
}

fn name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("name must have 1–100 characters"));
    }
    Ok(name.into())
}

pub(crate) fn scope_role(state: &AppState, user: &User, transfer: &Transfer) -> Option<Role> {
    let scope = transfer.organization()?;
    state
        .db
        .organization(&scope.organization_id)
        .ok()
        .flatten()?
        .role(&user.id, scope.team_id.as_deref())
}

pub(crate) fn can_manage(state: &AppState, user: &User, transfer: &Transfer) -> bool {
    if transfer.organization().is_some() {
        // The uploader's personal ownership is never a bypass after removal.
        scope_role(state, user, transfer).is_some_and(Role::write)
    } else {
        transfer.owner() == Some(user.id.as_str()) || is_admin(state, user)
    }
}

pub(crate) fn can_read(state: &AppState, user: &User, transfer: &Transfer) -> bool {
    if transfer.organization().is_some() {
        scope_role(state, user, transfer).is_some()
    } else {
        can_manage(state, user, transfer)
    }
}

pub(crate) fn require_write(
    state: &AppState,
    user: Option<&User>,
    transfer: &Transfer,
) -> Result<(), ApiError> {
    if transfer.organization().is_none() {
        return Ok(());
    }
    let user = user.ok_or(ApiError::Unauthorized)?;
    if can_manage(state, user, transfer) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub(crate) fn scope_for_create(
    state: &AppState,
    user: Option<&User>,
    org: Option<String>,
    team: Option<String>,
) -> Result<Option<(TransferOrganization, Retention)>, ApiError> {
    let Some(org) = org else {
        if team.is_some() {
            return Err(ApiError::BadRequest("team requires an organization"));
        }
        return Ok(None);
    };
    let user = user.ok_or(ApiError::Unauthorized)?;
    let value = state.db.organization(&org)?.ok_or(ApiError::Forbidden)?;
    if !value
        .role(&user.id, team.as_deref())
        .is_some_and(Role::write)
    {
        return Err(ApiError::Forbidden);
    }
    Ok(Some((
        TransferOrganization {
            organization_id: org,
            team_id: team,
        },
        value.retention,
    )))
}

#[derive(Deserialize)]
pub(crate) struct NameBody {
    name: String,
}

pub(crate) async fn create(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Json(body): Json<NameBody>,
) -> Result<Json<Organization>, ApiError> {
    let user = account(user)?;
    if state.demo {
        return Err(ApiError::Forbidden);
    }
    let org = Organization {
        id: uuid::Uuid::new_v4().to_string(),
        name: name(&body.name)?,
        members: BTreeMap::from([(user.id, Role::Owner)]),
        teams: BTreeMap::new(),
        retention: Retention::default(),
    };
    state.db.create_organization(&org)?;
    Ok(Json(org))
}

/// Non-admin members see only their own membership and team assignments.
fn visible(mut org: Organization, user: &User) -> Organization {
    if !org.role(&user.id, None).is_some_and(Role::administer) {
        org.members.retain(|id, _| id == &user.id);
        org.teams
            .retain(|_, team| team.members.contains_key(&user.id));
        for team in org.teams.values_mut() {
            team.members.retain(|id, _| id == &user.id);
        }
    }
    org
}

pub(crate) async fn list(
    State(state): State<AppState>,
    user: auth::CurrentUser,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let user = account(user)?;
    let mut result = Vec::new();
    for org in state.db.organizations_for(&user.id)? {
        let role = org.role(&user.id, None);
        let mut directory = BTreeMap::new();
        if role.is_some_and(Role::administer) {
            for id in org.members.keys() {
                if let Some(member) = state.db.user_by_id(id)? {
                    directory.insert(id.clone(), member.email);
                }
            }
        }
        let mut value = json!(visible(org, &user));
        value["my_role"] = json!(role);
        value["member_emails"] = json!(directory);
        result.push(value);
    }
    Ok(Json(result))
}

#[derive(Deserialize)]
pub(crate) struct MemberBody {
    email: String,
    #[serde(deserialize_with = "required_role")]
    role: Option<Role>,
}

fn required_role<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Role>, D::Error> {
    Option::<Role>::deserialize(d)
}

pub(crate) async fn membership(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<MemberBody>,
) -> Result<Json<Organization>, ApiError> {
    let user = account(user)?;
    if !state
        .db
        .organization(&id)?
        .and_then(|org| org.role(&user.id, None))
        .is_some_and(Role::administer)
    {
        return Err(ApiError::Forbidden);
    }
    let target = state
        .db
        .user_by_email(&body.email)?
        .ok_or(ApiError::BadRequest("account not found"))?;
    let org = state
        .db
        .modify_organization(&id, &user.id, |org, actor| {
            let old = org.members.get(&target.id).copied();
            if old == Some(Role::Owner)
                || body.role == Some(Role::Owner)
                || (actor != Role::Owner
                    && (old == Some(Role::Admin) || body.role == Some(Role::Admin)))
            {
                return Err(OrganizationError::Forbidden);
            }
            if let Some(role) = body.role {
                org.members.insert(target.id.clone(), role);
            } else {
                org.members.remove(&target.id);
                for team in org.teams.values_mut() {
                    team.members.remove(&target.id);
                }
            }
            Ok(())
        })
        .map_err(org_error)?;
    let _ = state
        .db
        .record_event("organization.membership", &user.email, &id);
    Ok(Json(org))
}

pub(crate) async fn create_team(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<NameBody>,
) -> Result<Json<Organization>, ApiError> {
    let user = account(user)?;
    let team = Team {
        id: uuid::Uuid::new_v4().to_string(),
        name: name(&body.name)?,
        members: BTreeMap::new(),
    };
    Ok(Json(
        state
            .db
            .modify_organization(&id, &user.id, |org, _| {
                org.teams.insert(team.id.clone(), team);
                Ok(())
            })
            .map_err(org_error)?,
    ))
}

pub(crate) async fn team_membership(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path((id, team)): Path<(String, String)>,
    Json(body): Json<MemberBody>,
) -> Result<Json<Organization>, ApiError> {
    let user = account(user)?;
    if !state
        .db
        .organization(&id)?
        .and_then(|org| org.role(&user.id, None))
        .is_some_and(Role::administer)
    {
        return Err(ApiError::Forbidden);
    }
    let target = state
        .db
        .user_by_email(&body.email)?
        .ok_or(ApiError::BadRequest("account not found"))?;
    Ok(Json(
        state
            .db
            .modify_organization(&id, &user.id, |org, _| {
                if !org.members.contains_key(&target.id) {
                    return Err(OrganizationError::Invalid(
                        "account must be an organization member",
                    ));
                }
                let team = org
                    .teams
                    .get_mut(&team)
                    .ok_or(OrganizationError::NotFound)?;
                match body.role {
                    Some(role @ (Role::Member | Role::Viewer)) => {
                        team.members.insert(target.id, role);
                    }
                    None => {
                        team.members.remove(&target.id);
                    }
                    _ => {
                        return Err(OrganizationError::Invalid(
                            "team role must be member or viewer",
                        ));
                    }
                }
                Ok(())
            })
            .map_err(org_error)?,
    ))
}

pub(crate) async fn retention(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<String>,
    Json(policy): Json<Retention>,
) -> Result<Json<Organization>, ApiError> {
    let user = account(user)?;
    if !policy.valid() {
        return Err(ApiError::BadRequest("invalid retention policy"));
    }
    let org = state
        .db
        .modify_organization(&id, &user.id, |org, _| {
            org.retention = policy;
            Ok(())
        })
        .map_err(org_error)?;
    let _ = state
        .db
        .record_event("organization.retention", &user.email, &id);
    Ok(Json(org))
}

pub(crate) async fn transfers(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = account(user)?;
    let org = state
        .db
        .organization(&id)?
        .filter(|org| org.members.contains_key(&user.id))
        .ok_or(ApiError::Forbidden)?;
    let transfers: Vec<_> = state.transfers.list()?.into_iter().filter_map(|t| {
        let scope = t.organization()?;
        if scope.organization_id != id { return None; }
        let role = org.role(&user.id, scope.team_id.as_deref())?;
        Some(json!({"id":t.id(),"state": t.state().as_str(),"team_id":scope.team_id,
            "expires_at":t.expires_at().unix_timestamp(),"files":t.files().len(),"can_manage":role.write()}))
    }).collect();
    Ok(Json(json!({"transfers": transfers})))
}

pub(crate) async fn page(user: auth::CurrentUser, headers: HeaderMap) -> Response {
    if user.0.is_none() {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    }
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    let body = format!(
        r#"<h1>{}</h1>
<p><a href="{prefix}/my">← {}</a></p>
<div class="card"><form id="create"><label>{}<input name="name" required maxlength="100"></label><button>{}</button></form></div>
<p id="message" role="status"></p><div id="organizations"></div>"#,
        if copy.lang == "en" {
            "Organizations"
        } else {
            "Organisationen"
        },
        if copy.lang == "en" {
            "My transfers"
        } else {
            "Meine Transfers"
        },
        if copy.lang == "en" {
            "Organization name"
        } else {
            "Name der Organisation"
        },
        if copy.lang == "en" {
            "Create"
        } else {
            "Anlegen"
        },
    );
    let script = r#"
const base = location.pathname.replace(/\/organizations\/?$/, '');
const root = document.querySelector('#organizations');
const message = document.querySelector('#message');
const en = document.documentElement.lang === 'en';
const tr=(de, eng)=>en?eng:de;
const roleName=r=>({owner:tr('Inhaber','Owner'),admin:'Admin',member:tr('Mitglied','Member'),viewer:tr('Leser','Viewer'),remove:tr('Entfernen','Remove')})[r]||r;
function el(tag, text, parent) { const n=document.createElement(tag); n.textContent=text; parent.append(n); return n; }
async function api(path, body) {
 const opts = body === undefined ? {} : {method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)};
 const r=await fetch(base+'/rest/organizations'+path,opts);
 if (!r.ok) throw new Error((await r.json().catch(()=>({}))).message || r.statusText);
 return r.json();
}
function form(parent, title, fields, submit) {
 const f=el('form','',parent); el('h3',title,f);
 for(const [name,type,value] of fields) {
  const l=el('label',name,f);
  const i=el(Array.isArray(type)?'select':'input','',l); i.name=name; i.required=true;
  if(Array.isArray(type)){for(const role of type){const o=el('option',roleName(role),i);o.value=role;}}
  else i.type=type;
  i.value=value ?? '';
 }
 el('button',tr('Speichern','Save'),f);
 f.addEventListener('submit',async e=>{e.preventDefault();try{await submit(Object.fromEntries(new FormData(f)));message.textContent=tr('Gespeichert','Saved');await load();}catch(e){message.textContent=e.message;}});
}
async function load() {
 root.replaceChildren();
 for(const org of await api('')) {
  const card=el('div','',root);card.className='card';el('h2',org.name,card);
  const own=org.my_role;
  const admin=own==='owner'||own==='admin';
  el('p',roleName(own),card);
  if(admin) for(const [id,role] of Object.entries(org.members))el('p',(org.member_emails[id]||id)+' · '+roleName(role),card);
  // The server is the authorization boundary; the role shown here is advisory.
  const path='/'+encodeURIComponent(org.id);
  const upload=(team)=>{const a=el('a',tr('Dateien senden','Send files'),card);a.href=base+'/?organization='+encodeURIComponent(org.id)+(team?'&team='+encodeURIComponent(team):'');};
  if(own!=='viewer') upload();
  for(const team of Object.values(org.teams)) {
   el('h3',team.name,card);if(own!=='viewer' && (admin||Object.values(team.members).includes('member')))upload(team.id);
   if(admin){for(const [id,role] of Object.entries(team.members))el('p',(org.member_emails[id]||id)+' · '+roleName(role),card);form(card,tr('Teammitgliedschaft','Team membership'),[['email','email',''],['role',['member','viewer','remove'],'member']],v=>api(path+'/teams/'+encodeURIComponent(team.id)+'/members',{email:v.email,role:v.role==='remove'?null:v.role}));}
  }
  const transferList=await api(path+'/transfers');
  el('h3',tr('Transfers','Transfers'),card);
  for(const t of transferList.transfers){
   const item=el('div','',card), id=encodeURIComponent(t.id);
   el('p',t.id+' · '+t.state+' · '+t.files+' '+tr('Dateien','files'),item);
   const audit=el('a',tr('Protokoll','Audit'),item);audit.href=base+'/my/'+id+'/audit.csv';
   if(t.state==='available'){const a=el('a',tr(' Freigabelink',' Share link'),item);a.href=base+'/t/'+id+'/';}
   if(t.can_manage && ['uploading','available'].includes(t.state)){
     const remove=el('button',tr('Schließen','Close'),item);remove.className='ghost';remove.addEventListener('click',async()=>{
       if(!confirm(tr('Transfer schließen und Dateien löschen?','Close the transfer and delete files?')))return;
       try{const r=await fetch(base+'/rest/transfer/'+id,{method:'DELETE'});if(!r.ok)throw new Error(r.statusText);await load();}catch(e){message.textContent=e.message;}
     });
   }
  }
  if(admin){
   form(card,'Team',[['name','text','']],v=>api(path+'/teams',v));
   form(card,tr('Mitgliedschaft','Membership'),[['email','email',''],['role',own==='owner'?['admin','member','viewer','remove']:['member','viewer','remove'],'member']],v=>api(path+'/members',{email:v.email,role:v.role==='remove'?null:v.role}));
   form(card,tr('Aufbewahrung','Retention'),[['max_transfer_days','number',org.retention.max_transfer_days],['metadata_days','number',org.retention.metadata_days],['draft_hours','number',org.retention.draft_hours]],v=>api(path+'/retention',Object.fromEntries(Object.entries(v).map(([k,val])=>[k,Number(val)]))));
  }
 }
}
document.querySelector('#create').addEventListener('submit',async e=>{e.preventDefault();try{await api('',Object.fromEntries(new FormData(e.target)));e.target.reset();await load();}catch(e){message.textContent=e.message;}});
load().catch(e=>message.textContent=e.message);
"#;
    let script = format!(
        r#"<script nonce="{}">{script}</script>"#,
        crate::page_nonce()
    );
    html(ui::shell(&copy, &body, &script))
}
