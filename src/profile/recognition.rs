use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{creator_secret, verify_creator};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Ambassador,
    Pioneer,
}

impl Role {
    pub const ALL: [Self; 2] = [Self::Ambassador, Self::Pioneer];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ambassador => "Embaixador",
            Self::Pioneer => "Pioneiro",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Ambassador => "E",
            Self::Pioneer => "P",
        }
    }

    fn message(self, identity: PublicKey) -> Vec<u8> {
        let mut message = b"Janjinha / Condecoracao / 1 / ".to_vec();
        message.extend_from_slice(self.tag().as_bytes());
        message.extend_from_slice(identity.as_bytes());
        message
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Grants {
    pub ambassador: Option<Signature>,
    pub pioneer: Option<Signature>,
}

impl Grants {
    pub fn issue(creator: &str, identity: PublicKey, role: Role) -> Option<String> {
        let signature = creator_secret(creator)?.sign(&role.message(identity));
        Some(format!(
            "J1-{}-{}",
            role.tag(),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }

    pub fn redeem(&mut self, identity: PublicKey, code: &str) -> Option<Role> {
        let code = code.trim().strip_prefix("J1-")?;
        let (kind, encoded) = code.split_once('-')?;
        let role = Role::ALL.into_iter().find(|role| role.tag() == kind)?;
        if encoded.len() != 86 {
            return None;
        }
        let bytes: [u8; 64] = URL_SAFE_NO_PAD.decode(encoded).ok()?.try_into().ok()?;
        let signature = Signature::from_bytes(&bytes);
        if !verify_creator(&role.message(identity), &signature) {
            return None;
        }
        match role {
            Role::Ambassador => self.ambassador = Some(signature),
            Role::Pioneer => self.pioneer = Some(signature),
        }
        Some(role)
    }

    pub fn signature(&self, role: Role) -> Option<&Signature> {
        match role {
            Role::Ambassador => self.ambassador.as_ref(),
            Role::Pioneer => self.pioneer.as_ref(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ambassador.is_none() && self.pioneer.is_none()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Recognition {
    pub identity: PublicKey,
    grants: Grants,
    proof: Signature,
}

impl Recognition {
    pub fn for_room(
        identity: &SecretKey,
        grants: Grants,
        host: PublicKey,
        access: Uuid,
        member: Uuid,
    ) -> Option<Self> {
        (!grants.is_empty()).then(|| Self {
            identity: identity.public(),
            grants,
            proof: identity.sign(&Self::room_message(host, access, member)),
        })
    }

    pub fn verify(&self, host: PublicKey, access: Uuid, member: Uuid) -> [bool; 2] {
        if self
            .identity
            .verify(&Self::room_message(host, access, member), &self.proof)
            .is_err()
        {
            return [false; 2];
        }
        Role::ALL.map(|role| {
            self.grants
                .signature(role)
                .is_some_and(|signature| verify_creator(&role.message(self.identity), signature))
        })
    }

    fn room_message(host: PublicKey, access: Uuid, member: Uuid) -> Vec<u8> {
        let mut message = b"Janjinha / Prova de condecoracao / 1".to_vec();
        message.extend_from_slice(host.as_bytes());
        message.extend_from_slice(access.as_bytes());
        message.extend_from_slice(member.as_bytes());
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_is_bound_to_member_and_room_and_requires_creator_grant() {
        let identity = SecretKey::generate();
        let host = SecretKey::generate().public();
        let access = Uuid::new_v4();
        let member = Uuid::new_v4();
        let grants = Grants {
            ambassador: Some(identity.sign(b"corrupted grant")),
            pioneer: None,
        };
        let proof = Recognition::for_room(&identity, grants, host, access, member).unwrap();
        let message = Recognition::room_message(host, access, member);
        assert!(identity.public().verify(&message, &proof.proof).is_ok());
        let swapped = Recognition::room_message(host, access, Uuid::new_v4());
        assert!(identity.public().verify(&swapped, &proof.proof).is_err());
        assert_eq!(proof.verify(host, access, member), [false; 2]);
        assert_eq!(proof.verify(host, Uuid::new_v4(), member), [false; 2]);
    }
}
