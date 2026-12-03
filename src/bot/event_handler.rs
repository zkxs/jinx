// This file is part of jinx. Copyright © 2025-2026 jinx contributors.
// jinx is licensed under the GNU AGPL v3.0 or any later version. See LICENSE file for full text.

use crate::bot::Data;
use crate::bot::util::{MessageExtensions as _, SafeDisplay as _};
use crate::bot::{BAKED_GLOBAL_COMMANDS, CUSTOM_ID_CHARACTER_LIMIT, GuildCreateEvent, util};
use crate::db::JinxDb;
use crate::error::{JinxError, JinxResult};
use crate::http::{gumroad, jinxxy};
use crate::license::{ActivationValidation, LicenseType};
use jiff::Timestamp;
use poise::{async_trait, serenity_prelude as serenity};
use regex::Regex;
use serenity::{
    ButtonStyle, Colour, Context, CreateActionRow, CreateButton, CreateComponent, CreateEmbed, CreateInputText,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateLabel, CreateMessage, CreateModal,
    CreateModalComponent, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption, CreateTextDisplay,
    EditInteractionResponse, Event, EventHandler, FullEvent, GenericChannelId, GuildId, InputTextStyle, Interaction,
    LabelComponent, Member, ModalComponent, ModalInteraction, RatelimitInfo,
};
use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

// discord component ids
/// custom_id format is: `{REGISTER_MODAL_ID}:{jinxxy_user_id}`
///
/// for legacy buttons the user_id will be absent and must be looked up from DB: guild.default_jinxxy_user
pub(in crate::bot) const REGISTER_MODAL_ID: &str = "jinx_register_modal";

/// custom_id format is: `{GUMROAD_MODAL_ID}:{jinxxy_user_id}:{license_key}`
pub(in crate::bot) const GUMROAD_MODAL_ID: &str = "jinx_gumroad_modal";

/// custom_id format is: `{REGISTER_BUTTON_ID}:{jinxxy_user_id}`
///
/// for legacy buttons the user_id will be absent and must be looked up from DB: guild.default_jinxxy_user
pub(in crate::bot) const REGISTER_BUTTON_ID: &str = "jinx_register_button";

/// custom_id format is: `{GUMROAD_BUTTON_ID}:{jinxxy_user_id}:{license_key}`
pub(in crate::bot) const GUMROAD_BUTTON_ID: &str = "jinx_gumroad_button";

pub(in crate::bot) const LICENSE_KEY_ID: &str = "jinx_license_key_input";

pub(in crate::bot) const PRODUCT_ID: &str = "jinx_product_id_input";

static GLOBAL_EASTER_EGG_1_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:you'?re|ur) +(?:cute|a +cutie)\b", // uh, let me explain: I'm really bored right now and I thought it'd be funny if the bot did something silly if you call it cute.
    )
    .expect("Failed to compile GLOBAL_EASTER_EGG_1_REGEX")
});

static GLOBAL_EASTER_EGG_2_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:who|who's|whos|who is) +(?:your|ur) +(?:dad|daddy|father|creator)\b", // I'm adding more easter eggs and no one can stop me
    )
    .expect("Failed to compile GLOBAL_EASTER_EGG_2_REGEX")
});

thread_local! {
    // trick to avoid a subtle performance edge case: https://docs.rs/regex/latest/regex/index.html#sharing-a-regex-across-threads-can-result-in-contention
    static EASTER_EGG_1_REGEX: Regex = GLOBAL_EASTER_EGG_1_REGEX.clone();
    static EASTER_EGG_2_REGEX: Regex = GLOBAL_EASTER_EGG_2_REGEX.clone();
}

#[async_trait]
impl EventHandler for Data {
    fn filter_event(&self, _context: &Context, event: &Event) -> bool {
        matches!(
            event,
            Event::CommandPermissionsUpdate(_) // maybe needed for cache maintenance?
            | Event::ChannelCreate(_) // needed for cache maintenance
            | Event::ChannelDelete(_) // needed for cache maintenance
            | Event::ChannelUpdate(_) // needed for cache maintenance
            | Event::GuildCreate(_) // needed for cache maintenance & our own logic
            | Event::GuildDelete(_) // needed for cache maintenance & our own logic
            | Event::GuildMemberAdd(_) // maybe needed for cache maintenance?
            | Event::GuildMemberRemove(_) // maybe needed for cache maintenance?
            | Event::GuildMemberUpdate(_) // maybe needed for cache maintenance?
            | Event::GuildMembersChunk(_) // maybe needed for cache maintenance?
            | Event::GuildRoleCreate(_) // maybe needed for cache maintenance?
            | Event::GuildRoleDelete(_) // needed for our own logic
            | Event::GuildRoleUpdate(_) // maybe needed for cache maintenance?
            | Event::GuildUpdate(_) // maybe needed for cache maintenance?
            | Event::MessageCreate(_) // needed for our own logic
            | Event::MessageUpdate(_) // needed for our own logic
            | Event::Ready(_) // needed for our own logic
            | Event::Resumed(_) // needed for our own logic
            | Event::UserUpdate(_) // maybe needed for cache maintenance?
            | Event::InteractionCreate(_) // needed for our own logic
            | Event::ThreadCreate(_) // maybe needed for cache maintenance?
            | Event::ThreadUpdate(_) // maybe needed for cache maintenance?
            | Event::ThreadDelete(_) // maybe needed for cache maintenance?
            | Event::ThreadListSync(_) // maybe needed for cache maintenance?
            | Event::ThreadMemberUpdate(_) // maybe needed for cache maintenance?
            | Event::ThreadMembersUpdate(_) // maybe needed for cache maintenance?
        )
    }

    async fn dispatch(&self, context: &Context, event: &FullEvent) {
        match event {
            // handle component interactions
            FullEvent::InteractionCreate {
                interaction: Interaction::Component(component_interaction),
                ..
            } => {
                // If a banned user creates a component interaction, tell them to fuck off
                match self.db.get_user_ban(component_interaction.user.id).await {
                    Ok(banned) => {
                        if banned {
                            info!(
                                "Failed component interaction event for banned user {}",
                                component_interaction.user.id.get()
                            );
                            if let Err(e) = component_interaction
                                .create_response(
                                    &context.http,
                                    CreateInteractionResponse::Message(
                                        CreateInteractionResponseMessage::default()
                                            .content("You are permanently banned from interacting with this bot.")
                                            .ephemeral(true),
                                    ),
                                )
                                .await
                            {
                                warn!("Error acknowledging component interaction {e:?}");
                            }
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check user ban: {e:?}");
                    }
                }

                // our custom ids are a static prefix followed by a ':', and then some dynamic value
                let custom_id = component_interaction.data.custom_id.as_str();
                let split_custom_id = match custom_id.split_once(':') {
                    Some((key, value)) => (key, Some(value)),
                    None => (custom_id, None),
                };
                #[allow(clippy::single_match)]
                // likely to add more matches later, so I'm leaving it like this because it's obnoxious to switch between `if let` and `match`
                match split_custom_id {
                    // create the register form when a user presses the register button
                    (REGISTER_BUTTON_ID, jinxxy_user_id) => {
                        let text = CreateTextDisplay::new(
                            "You can find your license key in your email receipt, or in your \
                            [Jinxxy inventory](<https://jinxxy.com/my/inventory>) by pressing the \"View Item\" button.",
                        );
                        let input = CreateInputText::new(InputTextStyle::Short, LICENSE_KEY_ID)
                            .placeholder("XXXX-cd071c534191");
                        let label = CreateLabel::input_text("Jinxxy License Key", input);
                        let components = [
                            CreateModalComponent::TextDisplay(text),
                            CreateModalComponent::Label(label),
                        ];
                        // proxy the jinxxy_user_id from the register button into the modal
                        // note that custom id can be AT MOST 100 characters long or Discord will explode
                        let custom_id = if let Some(jinxxy_user_id) = jinxxy_user_id {
                            format!("{REGISTER_MODAL_ID}:{jinxxy_user_id}")
                        } else {
                            REGISTER_MODAL_ID.to_string()
                        };
                        if custom_id.len() <= CUSTOM_ID_CHARACTER_LIMIT {
                            let modal =
                                CreateModal::new(custom_id, "Jinxxy License Registration").components(&components);
                            let response = CreateInteractionResponse::Modal(modal);
                            if let Err(e) = component_interaction.create_response(&context.http, response).await {
                                warn!("Error creating response to license registration modal: {e:?}");
                            }
                        } else {
                            warn!("Tried to create a custom modal ID longer than {CUSTOM_ID_CHARACTER_LIMIT}");
                            return;
                        }
                    }
                    // create the gumroad modal when user presses a button to continue
                    (GUMROAD_BUTTON_ID, Some(button_data)) => {
                        let guild_id = match component_interaction.guild_id {
                            Some(guild_id) => guild_id,
                            None => {
                                warn!("expected to be in a guild during gumroad button press");
                                return;
                            }
                        };

                        let form_instruction_text = CreateTextDisplay::new(
                            "Please provide the name of the Jinxxy product your Gumroad license matches. If you do not see your product listed, then migration is not enabled for it and you should contact the store owner for support.",
                        );
                        let next_step_text = CreateTextDisplay::new(
                            "After we verify your Gumroad license a 100% discount code will be created you can use to redeem your product on Jinxxy.",
                        );

                        if let Some((jinxxy_user_id, _gumroad_license_key)) = button_data.split_once(':') {
                            let transfers = match self.db.get_gumroad_transfers_for_store(jinxxy_user_id).await {
                                Ok(transfers) => transfers,
                                Err(e) => {
                                    warn!(
                                        "Error getting gumroad transfers for store during gumroad button press: {e:?}"
                                    );
                                    return;
                                }
                            };
                            let mut options = Vec::with_capacity(transfers.len());
                            for transfer in transfers {
                                let result = self
                                    .api_cache
                                    .get(&self.db, guild_id, jinxxy_user_id, |cache| {
                                        let product_name = cache.product_id_to_name(&transfer.product_id);
                                        let pretty_product_name = product_name.unwrap_or(&transfer.product_id);
                                        CreateSelectMenuOption::new(
                                            pretty_product_name.to_string(),
                                            transfer.gumroad_product_id,
                                        )
                                    })
                                    .await;
                                match result {
                                    Ok(option) => options.push(option),
                                    Err(e) => {
                                        warn!("Error reading API cache during gumroad button press: {e:?}");
                                        return;
                                    }
                                };
                            }

                            let input = CreateSelectMenu::new(
                                PRODUCT_ID,
                                CreateSelectMenuKind::String {
                                    options: options.into(),
                                },
                            );
                            let label = CreateLabel::select_menu("Product Name", input);
                            let components = [
                                CreateModalComponent::TextDisplay(form_instruction_text),
                                CreateModalComponent::Label(label),
                                CreateModalComponent::TextDisplay(next_step_text),
                            ];

                            // proxy the data from the button into the modal
                            // note that custom id can be AT MOST 100 characters long or Discord will explode
                            let custom_id = format!("{GUMROAD_MODAL_ID}:{button_data}");
                            if custom_id.len() <= CUSTOM_ID_CHARACTER_LIMIT {
                                let modal = CreateModal::new(custom_id, "Gumroad to Jinxxy License Migration")
                                    .components(&components);
                                let response = CreateInteractionResponse::Modal(modal);
                                if let Err(e) = component_interaction.create_response(&context.http, response).await {
                                    warn!("Error creating response to license registration modal: {e:?}");
                                }
                            } else {
                                warn!("Tried to create a custom modal ID longer than {CUSTOM_ID_CHARACTER_LIMIT}");
                                return;
                            }
                        } else {
                            // custom_id format was invalid
                            warn!("Invalid custom_id \"{custom_id}\"");
                            return;
                        }
                    }
                    (event_type, event_key) => {
                        warn!("Unknown component interaction custom_id: {event_type}:{event_key:?}");
                    }
                }
            }
            // handle modal interactions
            FullEvent::InteractionCreate {
                interaction: Interaction::Modal(modal_interaction),
                ..
            } => {
                // if a banned user somehow submits a modal, then drop the interaction.
                match self.db.get_user_ban(modal_interaction.user.id).await {
                    Ok(banned) => {
                        if banned {
                            info!(
                                "Ignored modal interaction event for banned user {}",
                                modal_interaction.user.id.get()
                            );
                            if let Err(e) = modal_interaction
                                .create_response(&context.http, CreateInteractionResponse::Acknowledge)
                                .await
                            {
                                warn!("Error acknowledging modal interaction {e:?}");
                            }
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check user ban: {e:?}");
                    }
                }

                // our custom ids are a static prefix optionally followed by a ':', and then some dynamic value
                let custom_id = modal_interaction.data.custom_id.as_str();
                let custom_id = match custom_id.split_once(':') {
                    Some((key, value)) => (key, Some(value)),
                    None => (custom_id, None),
                };
                // likely to add more matches later, so I'm suppressing this lint because it's obnoxious to switch between `if let` and `match`
                #[allow(clippy::single_match)]
                match custom_id {
                    // this is the code that handles a user submitting the register form. All the license activation logic lives here.
                    (REGISTER_MODAL_ID, jinxxy_user_id) => {
                        // this may take some time, so we defer the modal_interaction. If we don't ACK the interaction during the first 3s it is invalidated.
                        if let Err(e) = modal_interaction.defer_ephemeral(&context.http).await {
                            warn!("Error deferring modal interaction {e:?}");
                            return;
                        }
                        let start_time = Instant::now();
                        if let Err(e) =
                            handle_license_registration(self, context, modal_interaction, jinxxy_user_id).await
                        {
                            let elapsed_ms = start_time.elapsed().as_millis();
                            let nonce: u64 = util::generate_nonce();
                            let nonce = format!("{nonce:016X}");
                            error!("NONCE[{nonce}] Error registering license after {elapsed_ms}ms: {e:?}");
                            let safe_display = e.safe_display();
                            let embed = CreateEmbed::default()
                                .title("Registration Failure")
                                .description(format!("Caused by: {safe_display}\n\nIf you report this to the bot developer, include error code `{nonce}` in your report.\n\nBugs can be reported on [our GitHub](<https://github.com/zkxs/jinx/issues>) or in [our Discord](<https://discord.gg/aKkA6m26f9>)."))
                                .color(Colour::RED);
                            let edit = EditInteractionResponse::default().embed(embed);
                            if let Err(e) = modal_interaction.edit_response(&context.http, edit).await {
                                warn!("Error edit register modal response: {e:?}");
                                return;
                            }
                        }
                    }
                    (GUMROAD_MODAL_ID, Some(modal_data)) => {
                        // this may take some time, so we defer the modal_interaction. If we don't ACK the interaction during the first 3s it is invalidated.
                        if let Err(e) = modal_interaction.defer(&context.http).await {
                            warn!("Error deferring modal interaction {e:?}");
                            return;
                        }
                        let start_time = Instant::now();
                        if let Err(e) = handle_gumroad_migration(self, context, modal_interaction, modal_data).await {
                            let elapsed_ms = start_time.elapsed().as_millis();
                            let nonce: u64 = util::generate_nonce();
                            let nonce = format!("{nonce:016X}");
                            error!("NONCE[{nonce}] Error migrating gumroad license after {elapsed_ms}ms: {e:?}");
                            let safe_display = e.safe_display();
                            let embed = CreateEmbed::default()
                                .title("License Transfer Failure")
                                .description(format!("Caused by: {safe_display}\n\nIf you report this to the bot developer, include error code `{nonce}` in your report.\n\nBugs can be reported on [our GitHub](<https://github.com/zkxs/jinx/issues>) or in [our Discord](<https://discord.gg/aKkA6m26f9>)."))
                                .color(Colour::RED);
                            let edit = EditInteractionResponse::default().embed(embed);
                            if let Err(e) = modal_interaction.edit_response(&context.http, edit).await {
                                warn!("Error editing register modal response: {e:?}");
                                return;
                            }
                        }
                    }
                    (event_type, event_key) => {
                        warn!("Unknown modal interaction custom_id: {event_type}:{event_key:?}");
                    }
                }
            }
            FullEvent::InteractionCreate {
                interaction: Interaction::Command(command_interaction),
                ..
            } => {
                debug!(
                    "command \"{}\" invoked in {:?} by <@{}>",
                    command_interaction.data.name,
                    command_interaction.guild_id.map(|guild| guild.get()),
                    command_interaction.user.id.get()
                );
            }
            FullEvent::GuildMemberAddition { new_member, .. } => {
                // If a banned user joins a guild, do nothing
                match self.db.get_user_ban(new_member.user.id).await {
                    Ok(banned) => {
                        if banned {
                            info!("Ignored join event for banned user {}", new_member.user.id.get());
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check user ban: {e:?}");
                    }
                }

                if let Err(e) = grant_member_roles(self, context, new_member).await {
                    error!("Error granting roles on join: {e:?}");
                }
            }
            FullEvent::GuildRoleDelete {
                guild_id,
                removed_role_id,
                removed_role_data_if_available,
                ..
            } => {
                match self.db.delete_role(*guild_id, *removed_role_id).await {
                    Ok(deleted) => {
                        if deleted != 0 {
                            // only log role deletions if they were actually in the DB
                            info!(
                                "role {} was removed from guild {}. Data = {:?}",
                                removed_role_id.get(),
                                guild_id.get(),
                                removed_role_data_if_available
                            )
                        }
                    }
                    Err(e) => error!(
                        "Error cleaning up deleted role {} from guild {}. Data = {:?}; Error = {:?}",
                        removed_role_id.get(),
                        guild_id.get(),
                        removed_role_data_if_available,
                        e
                    ),
                };
            }
            // bot was added to a guild
            FullEvent::GuildCreate { guild, is_new, .. } => {
                let banned = self.db.get_guild_ban(guild.id).await.unwrap_or_else(|e| {
                    warn!("Error checking guild ban state: {e:?}");
                    false
                });
                if banned {
                    info!("Added to banned guild {}! Immediately leaving.", guild.id.get());
                    if let Err(e) = context.http.leave_guild(guild.id).await {
                        warn!("Error leaving guild {}: {:?}", guild.id.get(), e);
                    }
                } else {
                    // we handle these events in a background task so we can impose a rate limit
                    let result = self
                        .guild_create_event_tx
                        .send(GuildCreateEvent {
                            guild: guild.id,
                            is_new: *is_new,
                        })
                        .await;
                    if let Err(e) = result {
                        error!("Error sending GuildCreateEvent to background task: {e:?}");
                    }
                }
            }
            // bot was removed from a guild (kick, ban, or guild deleted) https://discord.com/developers/docs/events/gateway-events#guild-delete
            // If unavailable is false, the bot was removed from the guild, either by being kicked or banned.
            // If unavailable is true, the guild went offline due to an outage.
            // On startup, we get an event with `unavailable == false && full == None` for all guilds the bot used to be in but is kicked from
            FullEvent::GuildDelete { incomplete, full, .. } if !incomplete.unavailable => {
                // need to delete all guild:store links for this guild, then unregister all stores no longer linked in the DB
                let deleted_stores = match self.db.delete_guild(incomplete.id).await {
                    Ok(deleted_stores) => deleted_stores,
                    Err(e) => {
                        warn!("Error propagating guild delete to DB: {e:?}");
                        return;
                    }
                };
                for jinxxy_user_id in deleted_stores {
                    let result = self.api_cache.unregister_store_in_cache(jinxxy_user_id).await;
                    if let Err(e) = result {
                        warn!("Error unregistering store in cache during guild delete: {e:?}");
                        return;
                    }
                }
                info!("GuildDelete guild={:?} full={:?}", incomplete, full)
            }
            // handle incoming messages (channel/DM/etc)
            FullEvent::Message { new_message, .. } => {
                /*
                fun fact: even without MESSAGE_CONTENT intent, we still get message content in a few exceptional cases:
                - Content in messages that an app sends
                - Content in DMs with the app
                - Content in which the app is mentioned
                - Content of the message a message context menu command is used on

                So, basically any case where Discord thinks a user may actually intend for the bot to see the message.
                */

                // if a banned user messages the bot, ignore it
                match self.db.get_user_ban(new_message.author.id).await {
                    Ok(banned) => {
                        if banned {
                            info!("Ignored message event for banned user {}", new_message.author.id.get());
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check user ban: {e:?}");
                    }
                }

                if new_message.fixed_is_private(context).await.unwrap_or(true) {
                    debug!(
                        "Received DM id={}; channel={}; author={}: {}",
                        new_message.id.get(),
                        new_message.channel_id.get(),
                        new_message.author.id.get(),
                        new_message.content,
                    );

                    if !new_message.author.bot() {
                        let reply_content = "I am a Discord bot that grants roles to users when they register Jinxxy license keys. \
                    I do not work from DMs: I needs to be used in a server.\n\
                    For documentation, see <https://github.com/zkxs/jinx>\n\
                    For support, join https://discord.gg/aKkA6m26f9";
                        if let Err(e) = new_message.reply_ping(&context.http, reply_content).await {
                            warn!("Unable to reply to DM. Error: {:?}", e);
                        }
                    }
                } else if new_message.mentions_me(context).await.unwrap_or(false) {
                    if let Some(guild_id) = new_message.guild_id {
                        debug!(
                            "Mentioned! guild={}; id={}; channel={}; author={}: {}",
                            guild_id.get(),
                            new_message.id.get(),
                            new_message.channel_id.get(),
                            new_message.author.id.get(),
                            new_message.content
                        );
                    } else {
                        debug!(
                            "Mentioned in non-guild-context id={}; channel={}; author={}: {}",
                            new_message.id.get(),
                            new_message.channel_id.get(),
                            new_message.author.id.get(),
                            new_message.content,
                        );
                    }

                    // only enable easter eggs if the mentioning user is an owner
                    let can_easter_egg = !new_message.author.bot() && {
                        match self.db.is_user_owner(new_message.author.id.get()).await {
                            Ok(b) => b,
                            Err(e) => {
                                warn!("Error checking if easter egger is owner: {e:?}");
                                return;
                            }
                        }
                    };

                    // since we got mentioned we might as well do something funny here
                    if can_easter_egg && EASTER_EGG_1_REGEX.with(|regex| regex.is_match(new_message.content.as_str())) {
                        // Easter egg 1: when the owner says something matching a specific regex, try to reply
                        if let Err(e) = new_message.reply_ping(&context.http, "no, you! 😳").await {
                            warn!(
                                "Unable to reply to owner easter-egg 1 prompt. Falling back to reaction. Error: {:?}",
                                e
                            );
                            if let Err(e) = new_message.react(&context.http, '😳').await {
                                warn!("Unable to react to owner easter-egg 1 prompt: {:?}", e);
                            }
                        }
                    } else if can_easter_egg
                        && EASTER_EGG_2_REGEX.with(|regex| regex.is_match(new_message.content.as_str()))
                    {
                        // Easter egg 2: when the owner says something matching a specific regex, try to reply
                        if let Err(e) = new_message.reply_ping(&context.http, "…you are… 😩").await {
                            warn!(
                                "Unable to reply to owner easter-egg 2 prompt. Falling back to reaction. Error: {:?}",
                                e
                            );
                            if let Err(e) = new_message.react(&context.http, '😩').await {
                                warn!("Unable to react to owner easter-egg 2 prompt: {:?}", e);
                            }
                        }
                    } else {
                        // if anyone mentions the bot and we haven't already done the Easter egg, then try and add a reaction
                        let result = new_message.react(&context.http, '👀').await;
                        if let Err(e) = result {
                            warn!("Unable to react to bot mention: {:?}", e);
                        }
                    }
                }
            }
            // handle when messages are edited
            FullEvent::MessageUpdate {
                old_if_available,
                event,
                ..
            } => {
                // this MIGHT work on channel messages that mention the bot, but I haven't tested it.
                // this DOES work on DMs

                // if a banned user messages the bot, ignore it
                match self.db.get_user_ban(event.message.author.id).await {
                    Ok(banned) => {
                        if banned {
                            info!(
                                "Ignored message event for banned user {}",
                                event.message.author.id.get()
                            );
                            return;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check user ban: {e:?}");
                    }
                }

                if event.fixed_is_private(context).await.unwrap_or(true) {
                    if let Some(old) = old_if_available {
                        debug!(
                            "DM {} updated:\nold: {}\nnew: {}",
                            event.message.id.get(),
                            old.content,
                            event.message.content
                        );
                    } else {
                        debug!("DM {} updated: {}", event.message.id.get(), event.message.content);
                    }
                }
            }
            FullEvent::ShardsReady { total_shards, .. } => {
                debug!("{total_shards} shards ready. Registering global commands…");
                let commands_to_create = poise::builtins::create_application_commands(BAKED_GLOBAL_COMMANDS.as_slice());
                if let Err(e) = context.http.create_global_commands(&commands_to_create).await {
                    error!("Error registering global commands: {e:?}");
                } else {
                    debug!("global commands registered!");
                }
            }
            /*
            the docs claim this happens "when the cache has received and inserted all data from
            guilds" and that "this process happens upon starting your bot". HOWEVER, it apparently
            ALSO happens every single time the bot joins a new guild. To mitigate this, we'd need an
            AtomicBool and probably some janky handling for Resumed events
            */
            FullEvent::CacheReady { guilds, .. } => {
                debug!("cache ready! {} guilds.", guilds.len());
                match self.db.get_stale_guilds(guilds).await {
                    Ok(stale_guilds) => {
                        if !stale_guilds.is_empty() {
                            warn!(
                                "{} stale guilds detected. Consider running /delete_stale_guilds to forget them after you verify this is not a Discord outage.",
                                stale_guilds.len()
                            );
                        }
                    }
                    Err(e) => error!("Error enumerating stale guilds: {e:?}"),
                }
            }
            _ => {}
        }
    }

    async fn ratelimit(&self, data: RatelimitInfo) {
        // I'm curious if this ever happens. I'll debug log it for now and worry about it later.
        warn!("Ratelimit event: {:?}", data);
    }
}

/// Grant any missing roles to a member
async fn grant_member_roles(data: &Data, context: &Context, new_member: &Member) -> JinxResult<()> {
    let roles = data
        .db
        .get_roles_for_user(new_member.guild_id, new_member.user.id)
        .await?;
    let mut granted_roles = Vec::new();
    let mut errored_roles = Vec::new();
    for role in roles {
        if !new_member.roles.contains(&role) {
            let result = new_member.add_role(&context.http, role, Some("new user join")).await;
            if let Err(e) = result {
                warn!("Error adding role to new member. Skipping: {:?}", e);
                errored_roles.push(role);
            } else {
                granted_roles.push(role);
            }
        }
    }

    if !granted_roles.is_empty() || !errored_roles.is_empty() {
        debug!(
            "Granted missing roles to {} in {}",
            new_member.user.id.get(),
            new_member.guild_id.get()
        );

        // also send a notification to the guild owner bot log if it's set up for this guild
        if let Some(log_channel) = data.db.get_log_channel(new_member.guild_id).await? {
            let mut owner_message = format!(
                "<@{}> has rejoined the server and been granted the following roles:",
                new_member.user.id
            );
            for role in granted_roles {
                owner_message.push_str(format!("\n- <@&{}>", role.get()).as_str());
            }
            if !errored_roles.is_empty() {
                owner_message.push_str("\nCould not grant the following roles, likely due to missing permissions:");
                for role in errored_roles {
                    owner_message.push_str(format!("\n- <@&{}>", role.get()).as_str());
                }
            }

            let embed = CreateEmbed::default()
                .title("User Rejoin")
                .color(Colour::GOLD)
                .description(owner_message);
            let bot_log_message = CreateMessage::default().embed(embed);
            send_bot_log_message(
                data.db.clone(),
                context,
                new_member.guild_id,
                log_channel,
                bot_log_message,
            );
        }
    }

    Ok(())
}

async fn handle_gumroad_migration(
    data: &Data,
    context: &Context,
    modal_interaction: &ModalInteraction,
    modal_data: &str,
) -> JinxResult<()> {
    let start_time = Instant::now();

    let guild_id = modal_interaction
        .guild_id
        .ok_or_else(|| JinxError::new("expected to be in a guild"))?;

    let embed = if let Some((jinxxy_user_id, gumroad_license_key)) = modal_data.split_once(':') {
        // we've parsed the custom_id
        // next grab the gumroad_product_id from the modal response data
        let gumroad_product_id = modal_interaction.data.components.iter().find_map(|component| {
            if let ModalComponent::Label(label) = component
                && let LabelComponent::SelectMenu(select_menu) = &label.component
                && select_menu.custom_id == PRODUCT_ID
            {
                select_menu
                    .values
                    .first()
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
            } else {
                None
            }
        });

        if let Some(gumroad_product_id) = gumroad_product_id {
            if let Some(api_key) = data.db.get_jinxxy_api_key(guild_id, jinxxy_user_id).await? {
                if let Some(jinxxy_product_id) = data
                    .db
                    .gumroad_to_jinxxy_product_id(jinxxy_user_id, gumroad_product_id)
                    .await?
                {
                    let verification = gumroad::verify_license(gumroad_product_id, gumroad_license_key).await;
                    match verification {
                        Ok(true) => {
                            debug!(
                                "valid gumroad license for jinxxy store {} product {}",
                                jinxxy_user_id, gumroad_product_id
                            );

                            let jinxxy_discount_code = format!("GR_{gumroad_license_key}");
                            if jinxxy_discount_code.len() > 40 {
                                warn!("jinxxy_discount_code.len() > 40: this may cause a 500 from the Jinxxy API");
                            }

                            let discount_name = format!(
                                "Jinx transfer code for Discord user {}",
                                modal_interaction.user.id.get()
                            );

                            let discount_request = jinxxy::CreateDiscountCode::free_single_use(
                                jinxxy_discount_code.clone(),
                                discount_name,
                                jinxxy_product_id,
                            );
                            let code_is_new = jinxxy::create_discount_code(&api_key, discount_request).await?;

                            const REDEEM_INSTRUCTIONS: &str = "To redeem your product:\n\
                            1. Find its product page on Jinxxy and add it to your cart\n\
                            2. Enter the above code into the \"Promo Code\" box.\n\
                            3. Verify the item price updates to $0\n\
                            4. Check out normally";

                            let message = if code_is_new {
                                format!(
                                    "Your Jinxxy discount code is: `{}`\n\n{}",
                                    jinxxy_discount_code, REDEEM_INSTRUCTIONS
                                )
                            } else {
                                format!(
                                    "Your Jinxxy discount code was already created. In case you've forgotten it, here it is again: `{}`\n\n{}",
                                    jinxxy_discount_code, REDEEM_INSTRUCTIONS
                                )
                            };
                            CreateEmbed::default()
                                .title("Gumroad to Jinxxy Migration Success")
                                .description(message)
                                .color(Colour::DARK_GREEN)
                        }
                        Ok(false) => {
                            debug!("invalid gumroad license");
                            CreateEmbed::default()
                                .title("Gumroad to Jinxxy Migration Failure")
                                .description("Gumroad license is not valid")
                                .color(Colour::RED)
                        }
                        Err(e) => {
                            warn!("Error hitting gumroad API: {e:?}");
                            CreateEmbed::default()
                                .title("Gumroad to Jinxxy Migration Error")
                                .description("Unexpected error hitting Gumroad API")
                                .color(Colour::RED)
                        }
                    }
                } else {
                    // somehow between the modal submission and now the transfer mapping is gone, and we couldn't get the jinxxy product id
                    CreateEmbed::default()
                        .title("Gumroad to Jinxxy Migration Error")
                        .description("Product is invalid")
                        .color(Colour::RED)
                }
            } else {
                CreateEmbed::default()
                    .title("Jinx Misconfiguration")
                    .description("Jinxxy API key is not set: please contact the server administrator for support.")
                    .color(Colour::RED)
            }
        } else {
            // gumroad_product_id was unset. This shouldn't happen as it's mandatory in the modal.
            CreateEmbed::default()
                .title("Gumroad to Jinxxy Migration Error")
                .description("Product is invalid")
                .color(Colour::RED)
        }
    } else {
        // custom_id was invalid
        return Err(JinxError::sensitive(
            "Migrate button is invalid",
            format!("modal_data=\"{modal_data}\""),
        ));
    };

    let edit = EditInteractionResponse::default().embed(embed).components(&[]);
    let user_notification_result = modal_interaction.edit_response(&context.http, edit).await;
    if let Err(error) = user_notification_result {
        error!("Error updating message after gumroad modal: {:?}", error);
    }

    // log if gumroad transfer took a really long time
    let elapsed = start_time.elapsed();
    if elapsed > Duration::from_secs(5) {
        let elapsed_ms = elapsed.as_millis();
        warn!("Gumroad transfer took {elapsed_ms}ms");
    }

    Ok(())
}

async fn handle_license_registration(
    data: &Data,
    context: &Context,
    modal_interaction: &ModalInteraction,
    jinxxy_user_id: Option<&str>,
) -> JinxResult<()> {
    let start_time = Instant::now();
    let license_key = modal_interaction.data.components.iter().find_map(|component| {
        if let ModalComponent::Label(label) = component
            && let LabelComponent::InputText(input_text) = &label.component
            && input_text.custom_id == LICENSE_KEY_ID
        {
            input_text
                .value
                .as_deref()
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
        } else {
            None
        }
    });
    if let Some(license_key) = license_key {
        let guild_id = modal_interaction
            .guild_id
            .ok_or_else(|| JinxError::new("expected to be in a guild"))?;

        let jinxxy_user_id = match jinxxy_user_id {
            Some(jinxxy_user_id) => Cow::Borrowed(jinxxy_user_id),
            None => {
                // handle the case where we got a legacy button and therefore don't have an included jinxxy user id
                // we try and load it from the DB (which should work) and bitch if it fails
                let default_id = data.db.get_default_jinxxy_user_id(guild_id).await?;
                let default_id = default_id
                    .ok_or_else(|| JinxError::new("legacy register button did not have a default store set"))?;
                Cow::Owned(default_id)
            }
        };
        let user_id = modal_interaction.user.id;
        let license_type = LicenseType::identify(license_key);

        debug!(
            "got license in {} from <@{}> which looks like {}",
            guild_id.get(),
            user_id.get(),
            license_type
        );

        /*
        Generic fail message. This message is deterministic based solely on the user-provided string,
        which prevents leaking information regarding license validity. For example, different messages
        for different contexts could let someone distinguish between:
        - A valid license that has already been activated by someone else
        - A valid, previously unactivated license that was activated by someone else while going through this flow
        - An invalid license
        */
        let send_fail_message = async || {
            if matches!(license_type, LicenseType::Gumroad) {
                if data.db.store_can_gumroad_transfer(&jinxxy_user_id).await? {
                    // we hijack the normal fail message flow here and pivot into asking if the user wants to do a gumroad migration
                    let description = "Gumroad to Jinxxy migration is possible for some products in this Jinxxy store. To see if your license is eligible, press the button below:";
                    let buttons =
                        [
                            CreateButton::new(format!("{}:{}:{}", GUMROAD_BUTTON_ID, jinxxy_user_id, license_key))
                                .label("Migrate")
                                .style(ButtonStyle::Primary),
                        ];
                    let action_row = CreateActionRow::Buttons(buttons.as_ref().into());
                    let components = [CreateComponent::ActionRow(action_row)];
                    let embed = CreateEmbed::default()
                        .title("Gumroad to Jinxxy Migration")
                        .description(description);
                    let edit = EditInteractionResponse::default().embed(embed).components(&components);
                    modal_interaction
                        .edit_response(&context.http, edit)
                        .await
                        .map_err(Box::<JinxError>::from)?;
                    return Ok(());
                }
                data.db.increment_gumroad_failure_count(guild_id).await?;
            }

            if license_type.is_license() {
                debug!(
                    "failed to verify license in {} for <@{}> which looks like {}",
                    guild_id.get(),
                    user_id.get(),
                    license_type
                );
            } else {
                // if the user gave me something that I don't believe is a license, debug print it so I can learn if there's some weird case I need to handle
                debug!(
                    "failed to verify license \"{}\" in {} for <@{}> which looks like {}",
                    license_key,
                    guild_id.get(),
                    user_id.get(),
                    license_type
                );
            }

            let description = if license_type.is_jinxxy_license() {
                "The provided Jinxxy license key was not valid or is already in use".to_string()
            } else {
                let display_license_type = license_type.safe_display();
                format!(
                    "The provided Jinxxy license key was not valid or is already in use.\n\n\
                    This bot only supports **Jinxxy keys**, but you appear to have provided {display_license_type}. \
                    Please confirm you are providing the correct value to the correct bot. \
                    Jinxxy keys should look like `XXXX-cd071c534191` or `3642d957-c5d8-4d18-a1ae-cd071c534191`."
                )
            };
            let embed = CreateEmbed::default()
                .title("Jinxxy Product Registration Failed")
                .description(description)
                .color(Colour::RED);
            let edit = EditInteractionResponse::default().embed(embed);
            modal_interaction
                .edit_response(&context.http, edit)
                .await
                .map_err(Box::<JinxError>::from)?;

            // this evil thing is needed to let rust infer the return type of this closure
            Ok::<(), Box<JinxError>>(())
        };

        if let Some(api_key) = data.db.get_jinxxy_api_key(guild_id, &jinxxy_user_id).await? {
            let license = license_type.create_untrusted_jinxxy_license(license_key); // this filters out non-jinxxy licenses
            let license_response = if let Some(license) = license {
                util::retry_thrice(|| jinxxy::check_license(&api_key, license.clone(), true)).await?
            } else {
                // if the user has given us something that is very clearly not a Jinxxy license then don't even try hitting the API
                // this branch is what causes us to jump to the error message if the provided string doesn't look like a jinxxy license
                None
            };
            if let Some(license_info) = license_response {
                let member = modal_interaction
                    .member
                    .as_ref()
                    .ok_or_else(|| JinxError::new("expected to be in a guild"))?;

                let jinxxy_store_name = data
                    .db
                    .get_store_username(&jinxxy_user_id)
                    .await?
                    .map(Cow::Owned)
                    .unwrap_or(Cow::Borrowed(jinxxy_user_id.as_ref()));

                let (activations, mut validation) = if license_info.activations == 0 {
                    // API call saving check: we already know how many validations there are, so if there are 0 we don't need to query them
                    (None, Default::default())
                } else {
                    let activations = util::retry_thrice(|| {
                        jinxxy::get_license_activations(&api_key, &license_info.license_id, None)
                    })
                    .await?;
                    let validation = ActivationValidation::new(user_id, &activations);
                    (Some(activations), validation)
                };

                // verify no activations from unexpected users
                if validation.other_user || validation.locked {
                    // some other user has already activated this license. This is the NORMAL fail case. The other fail cases are abnormal.

                    // send a notification to the guild owner bot log if it's set up for this guild
                    if let Some(log_channel) = data.db.get_log_channel(guild_id).await? {
                        let message = if validation.locked {
                            format!(
                                "<@{}> attempted to activate the locked license `{}` for store {}. You can unlock this license with the `/unlock_license` command.",
                                user_id.get(),
                                license_info.license_id,
                                jinxxy_store_name,
                            )
                        } else {
                            let mut message = format!(
                                "<@{}> attempted to activate the license `{}` for store {} that has already been used by:",
                                user_id.get(),
                                license_info.license_id,
                                jinxxy_store_name,
                            );
                            activations
                                .iter()
                                .flat_map(|vec| vec.iter())
                                .flat_map(|activation| activation.try_into_user_id())
                                .for_each(|user_id| message.push_str(format!("\n- <@{user_id}>").as_str()));
                            message.push_str(
                                "\nYou can unblock the license transfer with the `/deactivate_license` command.",
                            );
                            message
                        };
                        info!("in {}, {}", guild_id, message);
                        let embed = CreateEmbed::default()
                            .title("Activation Denied")
                            .description(message)
                            .color(Colour::ORANGE);
                        let bot_log_message = CreateMessage::default().embed(embed);
                        send_bot_log_message(data.db.clone(), context, guild_id, log_channel, bot_log_message);
                    }

                    send_fail_message().await?;
                } else {
                    // log if multiple activations for this user
                    if validation.multiple {
                        warn!(
                            "in {} <@{}> is about to activate {}. User already has multiple activations: {:?}",
                            guild_id.get(),
                            user_id.get(),
                            license_info.license_id,
                            activations
                        );
                    }

                    // check our db to see if we have a record there
                    let activation_present_in_db = data
                        .db
                        .has_user_license_activations(&jinxxy_user_id, user_id.get(), &license_info.license_id)
                        .await?;

                    // calculate if we should grant roles
                    let grant_roles = if validation.own_user {
                        // if already activated grant roles now and skip next steps

                        if !activation_present_in_db {
                            if let Some(activation) = activations.iter().flatten().next() {
                                data.db
                                    .activate_license(
                                        &jinxxy_user_id,
                                        &license_info.license_id,
                                        &activation.id,
                                        user_id.get(),
                                        Some(&license_info.product_id),
                                        license_info.version_id(),
                                        &activation.created_at,
                                    )
                                    .await?;
                                warn!(
                                    "in {} <@{}> just activated {}, but it was not in the DB! That's weird. Restored via {}",
                                    guild_id.get(),
                                    user_id.get(),
                                    license_info.license_id,
                                    activation.id
                                );
                            } else {
                                warn!(
                                    "This should be impossible: we JUST validated this activation but now it is empty."
                                )
                            }
                        }
                        true
                    } else {
                        // we aren't activated, so we need to create the activation... and then check again to prevent race conditions
                        let new_activation_id = util::retry_thrice(|| {
                            jinxxy::create_license_activation(&api_key, &license_info.license_id, user_id.get())
                        })
                        .await?;
                        let created_at = Timestamp::now();
                        data.db
                            .activate_license(
                                &jinxxy_user_id,
                                &license_info.license_id,
                                &new_activation_id,
                                user_id.get(),
                                Some(&license_info.product_id),
                                license_info.version_id(),
                                &created_at,
                            )
                            .await?;
                        let activations = util::retry_thrice(|| {
                            jinxxy::get_license_activations(&api_key, &license_info.license_id, None)
                        })
                        .await?;
                        validation = ActivationValidation::new(user_id, &activations);

                        // log if multiple activations for different users
                        if validation.multiple {
                            warn!(
                                "in {} <@{}> just activated {} via {}. User already has multiple activations: {:?}",
                                guild_id.get(),
                                user_id.get(),
                                license_info.license_id,
                                new_activation_id,
                                activations
                            );
                        }

                        // create roles if no non-us activations
                        !(validation.other_user || validation.locked)
                    };
                    if validation.deadlocked() {
                        // Two different people just race-conditioned their way to multiple activations so this license is now rendered unusable ever again.
                        // A moderator can use `/deactivate_license` to fix this manually.
                        warn!(
                            "in {} license {} is deadlocked: multiple different users have somehow managed to activate it, rendering it unusable",
                            guild_id.get(),
                            license_info.license_id
                        );

                        // also send a notification to the guild owner bot log if it's set up for this guild
                        if let Some(log_channel) = data.db.get_log_channel(guild_id).await? {
                            let message = format!(
                                "<@{}> attempted to activate a deadlocked license `{}` for store {}. It shouldn't be possible, but multiple users have already activated this license. An admin can use the `/deactivate_license` command to fix this manually.",
                                user_id.get(),
                                license_info.license_id,
                                jinxxy_store_name,
                            );
                            let embed = CreateEmbed::default()
                                .title("Activation Error")
                                .description(message)
                                .color(Colour::RED);
                            let bot_log_message = CreateMessage::default().embed(embed);
                            send_bot_log_message(data.db.clone(), context, guild_id, log_channel, bot_log_message);
                        }
                    }

                    if grant_roles {
                        let roles = data
                            .db
                            .get_role_grants(guild_id, &license_info.new_product_version_id())
                            .await?;

                        let product_display_name = if let Some(product_version_info) = license_info.product_version_info
                        {
                            format!(
                                "{} (version {})",
                                license_info.product_name, product_version_info.product_version_name
                            )
                        } else {
                            license_info.product_name
                        };
                        if roles.is_empty() {
                            let embed = CreateEmbed::default()
                                .title("Registration Partial Success")
                                .description(format!("You have registered {product_display_name}, but there are no configured role links. Please notify the server owner and then try again after role links have been configured."))
                                .color(Colour::GOLD);

                            /*
                            Let the user know what happened.
                            Note that this can fail if the interaction has been invalidated, which happens in some cases:
                            - 3s after a non-acked interaction
                            - 15m after an acked interaction
                             */
                            let edit = EditInteractionResponse::default().embed(embed);
                            let user_notification_result = modal_interaction.edit_response(&context.http, edit).await;
                            if let Err(error) = user_notification_result {
                                error!("Error notifying user of license activation: {:?}", error);
                            }

                            // also send a notification to the guild owner bot log if it's set up for this guild
                            if let Some(log_channel) = data.db.get_log_channel(guild_id).await? {
                                let owner_message = format!(
                                    "<@{}> has registered the {} product, which has no configured roles!",
                                    user_id.get(),
                                    product_display_name
                                );
                                let embed = CreateEmbed::default()
                                    .title("License Activation")
                                    .color(Colour::GOLD)
                                    .description(owner_message);
                                let bot_log_message = CreateMessage::default().embed(embed);
                                send_bot_log_message(data.db.clone(), context, guild_id, log_channel, bot_log_message);
                            }
                        } else {
                            let mut client_message = format!(
                                "Congratulations, you are now registered as an owner of the {product_display_name} product and have been granted the following roles:"
                            );
                            let mut owner_message = format!(
                                "<@{}> has registered the {} product and has been granted the following roles:",
                                user_id.get(),
                                product_display_name
                            );
                            let mut errors: String = String::new();
                            for role in roles {
                                match member.add_role(&context.http, role, Some("license registration")).await {
                                    Ok(()) => {
                                        let bullet_point = format!("\n- <@&{}>", role.get());
                                        client_message.push_str(bullet_point.as_str());
                                        owner_message.push_str(bullet_point.as_str());
                                    }
                                    Err(e) => match e {
                                        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(
                                            http_error,
                                        )) if http_error.status_code == serenity::http::StatusCode::NOT_FOUND
                                            && http_error.error.message == "Unknown Role" =>
                                        {
                                            // this role no longer exists, so just delete it now and don't tell the user
                                            if let Err(e) = data.db.delete_role(guild_id, role).await {
                                                warn!("Error deleting role from DB during license registration: {e:?}");
                                            }
                                        }
                                        _ => {
                                            errors.push_str(format!("\n- <@&{}>", role.get()).as_str());
                                            warn!("in {} error granting role: {:?}", guild_id.get(), e);
                                        }
                                    },
                                }
                            }
                            let embed = if errors.is_empty() {
                                CreateEmbed::default()
                                    .title("Registration Success")
                                    .description(client_message)
                                    .color(Colour::DARK_GREEN)
                            } else {
                                let message = format!(
                                    "{client_message}\n\nFailed to grant access to roles:{errors}\nThe bot may lack permission to grant the above roles. Contact your server administrator for support."
                                );
                                CreateEmbed::default()
                                    .title("Registration Partial Success")
                                    .description(message)
                                    .color(Colour::ORANGE)
                            };

                            /*
                            Let the user know what happened.
                            Note that this can fail if the interaction has been invalidated, which happens in some cases:
                            - 3s after a non-acked interaction
                            - 15m after an acked interaction
                             */
                            let edit = EditInteractionResponse::default().embed(embed);
                            let user_notification_result = modal_interaction.edit_response(&context.http, edit).await;
                            if let Err(error) = user_notification_result {
                                error!("Error notifying user of license activation: {:?}", error);
                            }

                            // also send a notification to the guild owner bot log if it's set up for this guild
                            if let Some(log_channel) = data.db.get_log_channel(guild_id).await? {
                                let embed = CreateEmbed::default()
                                    .title("License Activation")
                                    .description(owner_message);
                                let bot_log_message = CreateMessage::default().embed(embed);
                                let bot_log_message = if errors.is_empty() {
                                    bot_log_message
                                } else {
                                    let error_embed = CreateEmbed::default()
                                        .title("Role Grant Error")
                                        .description(format!("Failed to grant <@{}> access to the following roles:{}\nPlease check bot permissions.", user_id.get(), errors))
                                        .color(Colour::RED);
                                    bot_log_message.embed(error_embed)
                                };
                                send_bot_log_message(data.db.clone(), context, guild_id, log_channel, bot_log_message);
                            }
                        }
                    } else {
                        // license activation check failed. This happens if we created an activation but the double check failed due to finding a second user's activation.
                        send_fail_message().await?;
                    }
                }
            } else {
                // could not find a matching license in Jinxxy
                send_fail_message().await?;
            }
        } else {
            let embed = CreateEmbed::default()
                .title("Jinx Misconfiguration")
                .description("Jinxxy API key is not set: please contact the server administrator for support.")
                .color(Colour::RED);
            let edit = EditInteractionResponse::default().embed(embed);
            let user_notification_result = modal_interaction.edit_response(&context.http, edit).await;
            if let Err(error) = user_notification_result {
                error!("Error notifying user of unset API key: {:?}", error);
            }
        }
    } else {
        // User did not provide a license string, or provided all whitespace or something weird like that.
        let embed = CreateEmbed::default()
            .title("Registration Failure")
            .description("You must provide a license key")
            .color(Colour::RED);
        let edit = EditInteractionResponse::default().embed(embed);
        let user_notification_result = modal_interaction.edit_response(&context.http, edit).await;
        if let Err(error) = user_notification_result {
            error!("Error notifying user of missing license key: {:?}", error);
        }
    }

    // log if license registration took a really long time
    let elapsed = start_time.elapsed();
    if elapsed > Duration::from_secs(5) {
        let elapsed_ms = elapsed.as_millis();
        warn!("License registration took {elapsed_ms}ms");
    }

    Ok(())
}

/// Send the bot log message to the specified log channel, and handles all errors sending the message via increasingly dramatic approaches.
/// 1. Attempt to DM the guild owner
/// 2. Ping the highest mentionable role in the first channel that can be messaged
///
/// If any attempt to notify of a misconfigured log channel succeeds, the log channel will be unset, otherise it will be left alone.
fn send_bot_log_message(
    db: JinxDb,
    context: &Context,
    guild_id: GuildId,
    log_channel: GenericChannelId,
    bot_log_message: CreateMessage<'static>,
) {
    let cache = context.cache.clone();
    let http = context.http.clone();
    tokio::task::spawn(async move {
        let result = log_channel.send_message(&http, bot_log_message).await;
        if let Err(mystery_error) = result {
            match mystery_error {
                serenity::Error::Http(serenity::HttpError::UnsuccessfulRequest(error)) if error.status_code == 403 => {
                    // Handle the case where we have missing access. This happens sometimes if a guild owner screws up their
                    // log channel, for example by deleting it or fucking up the permissions.

                    // fist, try messaging the owner
                    if let Some((owner, message)) = cache.guild(guild_id).map(|guild| {
                        let message = CreateMessage::default().content(format!(
                            "My log channel in \"{}\" is no longer working. Please use `/set_log_channel` to fix it.",
                            guild.name
                        ));
                        (guild.owner_id, message)
                    }) {
                        match owner.direct_message(&http, message).await {
                            Ok(_) => {
                                // WE DID IT
                                info!(
                                    "Error logging to log channel in {}, but was able to notify guild owner. {:?}",
                                    guild_id.get(),
                                    error
                                );
                                if let Err(e) = db.set_log_channel(guild_id, None).await {
                                    warn!("Error unsetting log channel: {e:?}");
                                }
                                return;
                            }
                            Err(e) => {
                                info!(
                                    "Error logging to log channel in {}, and was unable to DM guild owner: {:?}",
                                    guild_id.get(),
                                    e
                                );
                            }
                        };

                        /*
                        Next, we start trying to ping the owner in every channel
                        This has a pretty high chance of being off-topic in some #announcements or #rules channel if we go in sorted order, but
                        any other order is objectively worse. HOPEFULLY the bot can't actually send messages to those channels, but some guilds
                        give the bot Administrator. So this is disabled behind a db feature flag until I decide if it's worth it.
                        */
                        if db.can_nag_public_channels().await.unwrap_or(false) {
                            // wait a bit between trying next method
                            tokio::time::sleep(Duration::from_secs(1)).await;

                            match util::sorted_channels(&cache, guild_id) {
                                Ok(channels) => {
                                    let message = CreateMessage::default()
                                        .content(format!("<@{}>, my log channel <#{}> is no longer working. Please use `/set_log_channel` to fix it.", owner.get(), log_channel.get()));

                                    for (_position, channel_id) in channels {
                                        match message.clone().execute(&http, channel_id.widen()).await {
                                            Ok(_) => {
                                                // WE DID IT
                                                info!(
                                                    "Error logging to log channel in {}, but was able to ping some arbitrary channel. {:?}",
                                                    guild_id.get(),
                                                    error
                                                );
                                                if let Err(e) = db.set_log_channel(guild_id, None).await {
                                                    warn!("Error unsetting log channel: {e:?}");
                                                }
                                                return;
                                            }
                                            Err(_e) => {
                                                // wait a bit between each message attempt
                                                tokio::time::sleep(Duration::from_secs(5)).await;
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!("Error listing channels in {}: {:?}", guild_id.get(), e);
                                }
                            }
                        }
                    }

                    // If nothing worked, log this as info and give up
                    info!(
                        "Error logging to log channel {} in {}, and was unable to contact owners. {:?}",
                        log_channel.get(),
                        guild_id.get(),
                        error
                    )
                }
                _ => {
                    // In all other cases where we've gotten some mystery error, log this as a warning
                    warn!(
                        "Error logging to log channel {} in {}: {:?}",
                        log_channel.get(),
                        guild_id.get(),
                        mystery_error
                    )
                }
            }
        }
    });
}
