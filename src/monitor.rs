//! Account-scoped update streams. LR3, LR4 and feeders use one socket per family.
//! LR5 uses its device snapshot endpoint every 30 seconds.
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest},
};
use uuid::Uuid;

use crate::{Error, Family, Result, Robot, Session, robot};

#[derive(Clone, Debug)]
pub struct RobotUpdate {
    pub family: Family,
    pub id: String,
    pub data: Value,
}

/// Owns the workers and yields updates or recoverable connection errors.
/// Each worker independently reconnects. Dropping the subscription cancels them all.
pub struct Subscription {
    rx: mpsc::Receiver<Result<RobotUpdate>>,
    workers: Vec<JoinHandle<()>>,
}

impl Subscription {
    pub(crate) fn new(session: &Session, robots: &[Robot]) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let mut groups: HashMap<Family, Vec<String>> = HashMap::new();
        let mut workers = vec![];
        for robot in robots {
            if robot.family == Family::LitterRobot5 {
                workers.push(tokio::spawn(poll(
                    session.clone(),
                    robot.clone(),
                    tx.clone(),
                )));
            } else {
                groups.entry(robot.family).or_default().push(robot.id());
            }
        }
        for (family, ids) in groups {
            let session = session.clone();
            let tx = tx.clone();
            workers.push(tokio::spawn(async move {
                let mut delay = 1;
                loop {
                    let result = listen(&session, family, &ids, &tx).await;
                    match result {
                        Err(e) => {
                            if tx.send(Err(e)).await.is_err() {
                                break;
                            }
                        }
                        Ok(()) => delay = 1,
                    }
                    sleep(Duration::from_secs(delay)).await;
                    delay = (delay * 2).min(300);
                }
            }));
        }
        Self { rx, workers }
    }

    pub async fn recv(&mut self) -> Option<Result<RobotUpdate>> {
        self.rx.recv().await
    }

    pub async fn close(mut self) {
        for worker in &self.workers {
            worker.abort();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.await;
        }
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        for task in &self.workers {
            task.abort();
        }
    }
}

async fn poll(session: Session, robot: Robot, tx: mpsc::Sender<Result<RobotUpdate>>) {
    let mut delay = 30;
    loop {
        let result = match robot.fetch_snapshot(&session).await {
            Ok(data) => {
                delay = 30;
                Ok(RobotUpdate {
                    family: robot.family,
                    id: robot.id(),
                    data,
                })
            }
            Err(e) => {
                delay = (delay * 3 / 2).min(300);
                Err(e)
            }
        };
        if tx.send(result).await.is_err() {
            break;
        }
        sleep(Duration::from_secs(delay)).await;
    }
}

struct Handshake {
    url: url::Url,
    frames: Vec<Value>,
    authorization_header: Option<String>,
}
fn handshake(session: &Session, family: Family, ids: &[String], auth: String) -> Result<Handshake> {
    let address = match family {
        Family::LitterRobot3 => "wss://8s1fz54a82.execute-api.us-east-1.amazonaws.com/prod",
        Family::LitterRobot4 => "wss://lr4.iothings.site/graphql/realtime",
        Family::FeederRobot => "wss://cognito.hasura.iothings.site/v1/graphql",
        Family::LitterRobot5 => return Err(Error::Unsupported("LR5 uses polling".into())),
    };
    let mut url = session.route(address)?;
    // Test gateways can share a single HTTP listener for HTTP and WS endpoints.
    if url.scheme() == "http" {
        url.set_scheme("ws").expect("valid WebSocket URL");
    }
    let mut frames = vec![];
    let mut authorization_header = None;
    match family {
        Family::LitterRobot3 => {
            authorization_header = Some(auth);
            frames.push(json!({"action":"ping"}));
        }
        Family::LitterRobot4 => {
            let authorization = json!({"Authorization":auth,"host":"lr4.iothings.site"});
            url.query_pairs_mut()
                .append_pair("header", &STANDARD.encode(authorization.to_string()))
                .append_pair("payload", &STANDARD.encode("{}"));
            let query = format!(
                "subscription GetLR4ByUser($userId:String!) {{ litterRobot4StateSubscriptionByUser(userId:$userId) {{ robots {} }} }}",
                robot::LR4_MODEL
            );
            let data = json!({"query":query,"variables":{"userId":session.user_id()?}});
            frames.push(
                json!({"type":"start","id":Uuid::new_v4().to_string(),"payload":{
                    "data":data.to_string(),"extensions":{"authorization":authorization}
                }}),
            );
        }
        Family::FeederRobot => {
            frames.push(
                json!({"type":"connection_init","payload":{"headers":{"Authorization":auth}}}),
            );
            let query = format!(
                "subscription GetFeeder($id:Int!) {{ feeder_unit_by_pk(id:$id) {} }}",
                robot::feeder_model()
            );
            for id in ids {
                frames.push(json!({"type":"start","id":Uuid::new_v4().to_string(),"payload":{
                    "query":query,"variables":{"id":id.parse::<i32>().map_err(|_| Error::Invalid("Invalid feeder ID".into()))?}
                }}));
            }
        }
        Family::LitterRobot5 => unreachable!(),
    }
    Ok(Handshake {
        url,
        frames,
        authorization_header,
    })
}

fn updates(family: Family, msg: Value, ids: &[String]) -> Vec<RobotUpdate> {
    let (records, field) = match family {
        Family::LitterRobot3 if msg["type"] == "MODIFY" && msg["name"] == "LitterRobot" => {
            (vec![&msg["data"]], "litterRobotId")
        }
        Family::LitterRobot4 if msg["type"] == "data" => (
            msg.pointer("/payload/data/litterRobot4StateSubscriptionByUser/robots")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .collect(),
            "unitId",
        ),
        Family::FeederRobot if msg["type"] == "data" => {
            (vec![&msg["payload"]["data"]["feeder_unit_by_pk"]], "id")
        }
        _ => return vec![],
    };
    records
        .into_iter()
        .filter_map(|row| {
            let id = match &row[field] {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            ids.contains(&id).then(|| RobotUpdate {
                family,
                id,
                data: row.clone(),
            })
        })
        .collect()
}

async fn listen(
    session: &Session,
    family: Family,
    ids: &[String],
    tx: &mpsc::Sender<Result<RobotUpdate>>,
) -> Result<()> {
    let auth = format!("Bearer {}", session.id_token().await?);
    let init = handshake(session, family, ids, auth)?;
    let mut request = init
        .url
        .as_str()
        .into_client_request()
        .map_err(|_| Error::Protocol("Invalid WebSocket URL".into()))?;
    if let Some(auth) = init.authorization_header {
        let mut value = reqwest::header::HeaderValue::from_str(&auth)
            .map_err(|_| Error::Auth("Invalid token header".into()))?;
        value.set_sensitive(true);
        request.headers_mut().insert("authorization", value);
    } else {
        request
            .headers_mut()
            .insert("sec-websocket-protocol", "graphql-ws".parse().unwrap());
    }
    request.headers_mut().insert(
        "user-agent",
        concat!("litterbot/", env!("CARGO_PKG_VERSION"))
            .parse()
            .unwrap(),
    );
    let (mut ws, _) = timeout(
        Duration::from_secs(30),
        connect_async_with_config(request, Some(crate::session::ws_config()), false),
    )
    .await
    .map_err(|_| Error::Protocol("Timed out connecting to update service".into()))?
    .map_err(|_| Error::Protocol(format!("Could not connect to {family:?} update service")))?;
    for frame in init.frames {
        timeout(
            Duration::from_secs(15),
            ws.send(Message::text(frame.to_string())),
        )
        .await
        .map_err(|_| Error::Protocol("Sending subscription timed out".into()))?
        .map_err(|_| Error::Protocol("Subscription request failed".into()))?;
    }
    let stale = Duration::from_secs(if family == Family::LitterRobot3 {
        3600
    } else {
        180
    });
    while let Some(frame) = timeout(stale, ws.next())
        .await
        .map_err(|_| Error::Protocol("Robot update connection went idle".into()))?
    {
        match frame.map_err(|_| Error::Protocol("Robot update connection interrupted".into()))? {
            Message::Text(text) => {
                let msg: Value = serde_json::from_str(&text)
                    .map_err(|_| Error::Protocol("Invalid update message".into()))?;
                // A keepalive says nothing about the lifetime of individual
                // operations. Recreate the family socket and all its operations
                // if even one is terminated, including partial GraphQL failures.
                if matches!(
                    msg["type"].as_str(),
                    Some("error" | "connection_error" | "complete")
                ) || [&msg["errors"], &msg["payload"]["errors"]]
                    .iter()
                    .any(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                {
                    return Err(Error::Protocol(format!(
                        "{family:?} update subscription ended or was rejected"
                    )));
                }
                for update in updates(family, msg, ids) {
                    if tx.send(Ok(update)).await.is_err() {
                        return Ok(());
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subscriptions_route_by_family_and_id() {
        let msg = json!({"type":"data","payload":{"data":{"litterRobot4StateSubscriptionByUser":{"robots":[{"unitId":"A"},{"unitId":"B"}]}}}});
        let got = updates(Family::LitterRobot4, msg, &["B".into()]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "B");
        assert!(
            updates(
                Family::LitterRobot3,
                json!({"type":"MODIFY","name":"Other","data":{"litterRobotId":"A"}}),
                &["A".into()]
            )
            .is_empty()
        );
        let feeder = json!({"type":"data","payload":{"data":{"feeder_unit_by_pk":{"id":42}}}});
        assert_eq!(
            updates(Family::FeederRobot, feeder, &["42".into()])[0].id,
            "42"
        );
    }
}
