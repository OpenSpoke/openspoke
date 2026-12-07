package FleetGitRepos {
    doc /* Fleet の GitRepo と配り先のクラスターを表した例。
           配信先は targets[].clusterSelector.matchLabels.cluster-name の値。state は取得時点の表示状態。 */

    enum def Layer { core; application; otherRepo; }
    enum def State { ready; modified; notReady; errApplied; }

    part def Repo { attribute url : ScalarValues::String; }
    part def Cluster;
    part def GitRepo {
        ref part repo : Repo;
        attribute paths : ScalarValues::String[1..*];
        ref part targets : Cluster[1..*];
        attribute pollingInterval : ScalarValues::String;
        attribute layer : Layer;
        attribute state : State;
    }

    part repo_openspoke : Repo { :>> url = "github.com/your-org-name/openspoke"; }
    part repo_app : Repo { :>> url = "github.com/your-org-name/example-app"; }
    part repo_gitlab_app : Repo { :>> url = "gitlab.example.com/your-org-name/example-app2"; }

    part hub : Cluster;
    part 'example-cluster-01' : Cluster;
    part 'example-cluster-02' : Cluster;

    part 'gr_hub-kernel' : GitRepo {
        :>> repo = repo_openspoke; :>> paths = "hub/manifests/kernel";
        :>> targets = hub;
        :>> pollingInterval = "1m0s"; :>> layer = Layer::core; :>> state = State::ready;
    }
    part 'gr_hub-mcp' : GitRepo {
        :>> repo = repo_openspoke; :>> paths = "hub/manifests/mcp";
        :>> targets = hub;
        :>> pollingInterval = "5m0s"; :>> layer = Layer::core; :>> state = State::modified;
    }
    part 'gr_spoke-kernel' : GitRepo {
        :>> repo = repo_openspoke; :>> paths = "spoke/kubernetes/template/kernel";
        :>> targets = (hub, 'example-cluster-01', 'example-cluster-02');
        :>> pollingInterval = "5m0s"; :>> layer = Layer::core; :>> state = State::ready;
    }
    part gr_app : GitRepo {
        :>> repo = repo_app; :>> paths = ("manifests/base", "manifests/overlays/prod");
        :>> targets = 'example-cluster-01';
        :>> pollingInterval = "5m0s"; :>> layer = Layer::application; :>> state = State::notReady;
    }
    part gr_app2 : GitRepo {
        :>> repo = repo_gitlab_app; :>> paths = "manifests";
        :>> targets = 'example-cluster-02';
        :>> pollingInterval = "15m0s"; :>> layer = Layer::otherRepo; :>> state = State::errApplied;
    }
}
