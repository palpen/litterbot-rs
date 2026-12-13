//! Run with LITTER_ROBOT_USERNAME and LITTER_ROBOT_PASSWORD in the environment.
use litterbot::Account;
use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let username = env::var("LITTER_ROBOT_USERNAME")?;
    let password = env::var("LITTER_ROBOT_PASSWORD")?;
    let mut account = Account::login(&username, &password).await?;
    account.load_robots().await?;
    for robot in &account.robots {
        println!("{} ({}) — {}", robot.name(), robot.model(), robot.serial());
    }
    for (family, error) in &account.discovery_errors {
        eprintln!("Could not load {family:?}: {error}");
    }

    account.load_pets().await?;
    for pet in &account.pets {
        println!("{}", pet.summary());
    }
    Ok(())
}
