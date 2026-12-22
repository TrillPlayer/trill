#!/bin/bash
# Let Trill's tagged builds upload to Google Play. Run it once, in Google Cloud
# Shell (https://shell.cloud.google.com), signed in as the Play Console owner.
#
# It creates a Google Cloud project with a service account that only version
# tags in TrillPlayer/trill can use. No key is created, so there's none to leak.
# Running it again reuses the project. The account can do nothing in Play until
# it's invited there.
set -euo pipefail

repo=1483518674 # TrillPlayer/trill. The number survives a rename; the name could be reused.
label=trill-play
account=play-upload
project=$(gcloud projects list --filter="labels.purpose=$label AND lifecycleState=ACTIVE" --format='value(projectId)' --limit=1)
if [[ -z $project ]]; then
    project=trill-play-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')
    gcloud projects create "$project" --name="Trill Play uploads" --labels="purpose=$label"
fi
email=$account@$project.iam.gserviceaccount.com
number=$(gcloud projects describe "$project" --format='value(projectNumber)')
pool=projects/$number/locations/global/workloadIdentityPools/github

gcloud services enable androidpublisher.googleapis.com iam.googleapis.com \
    iamcredentials.googleapis.com sts.googleapis.com --project="$project"
gcloud iam service-accounts describe "$email" --project="$project" >/dev/null 2>&1 ||
    gcloud iam service-accounts create "$account" --project="$project" --display-name="Trill Play uploads"
gcloud iam workload-identity-pools describe github --project="$project" --location=global >/dev/null 2>&1 ||
    gcloud iam workload-identity-pools create github --project="$project" --location=global --display-name=GitHub
gcloud iam workload-identity-pools providers describe trill --project="$project" --location=global \
    --workload-identity-pool=github >/dev/null 2>&1 ||
    gcloud iam workload-identity-pools providers create-oidc trill --project="$project" --location=global \
        --workload-identity-pool=github --issuer-uri=https://token.actions.githubusercontent.com \
        --attribute-mapping="google.subject=assertion.sub,attribute.repository_id=assertion.repository_id" \
        --attribute-condition="assertion.repository_id == '$repo' && assertion.ref.startsWith('refs/tags/v')"
# A new service account can take a few seconds to appear.
for try in 1 2 3 4 5 6; do
    gcloud iam service-accounts add-iam-policy-binding "$email" --project="$project" \
        --role=roles/iam.workloadIdentityUser \
        --member="principalSet://iam.googleapis.com/$pool/attribute.repository_id/$repo" >/dev/null && break
    (( try < 6 )) || exit 1
    sleep 10
done

cat <<DONE

Done. Neither line below is a secret:

PLAY_SERVICE_ACCOUNT=$email
PLAY_IDENTITY_PROVIDER=$pool/providers/trill

Next, invite $email in Play Console, under Users and permissions.
DONE
